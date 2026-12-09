import { AxeBuilder } from "@axe-core/playwright";
import { test as base, expect, type Page } from "@playwright/test";
import {
  previewPort,
  servicePortForWorker,
  webappPortForWorker,
} from "./ports";
import { startWorkerServer, type WorkerServer } from "./worker-server.js";

const createdThreadsByPage = new WeakMap<Page, Set<string>>();

function createdThreadsFor(page: Page): Set<string> {
  let threads = createdThreadsByPage.get(page);
  if (!threads) {
    threads = new Set();
    createdThreadsByPage.set(page, threads);
  }
  return threads;
}

// Records a thread created via page.request so the test's teardown removes it
// from the worker's service. Threads created through the browser page are
// tracked automatically, and all workspace folders and documents in the
// worker's isolated service are swept after each test.
export function trackCreatedThread(page: Page, id: string) {
  createdThreadsFor(page).add(id);
}

function stringField(value: unknown, key: string): string | null {
  if (typeof value !== "object" || value === null) {
    return null;
  }
  const field: unknown = Reflect.get(value, key);
  return typeof field === "string" ? field : null;
}

function isWorkspaceResponse(
  value: unknown,
): value is { items: { id: string; kind: string; parentId: string | null }[] } {
  return (
    typeof value === "object" &&
    value !== null &&
    "items" in value &&
    Array.isArray(value.items)
  );
}

// Fails any test whose page requests something outside the worker's webapp
// origin, and stops the request, so runs need no network beyond loopback and
// the webapp's rule against other origins holds in real browsers.
export const test = base.extend<
  {
    sameOriginOnly: void;
    cleanupCreated: void;
  },
  {
    workerServer: WorkerServer;
    servicePort: number;
  }
>({
  workerServer: [
    async ({ browserName }, provide, workerInfo) => {
      // Reference a built-in worker option so the destructuring pattern is
      // non-empty for Oxlint without launching a browser early.
      void browserName;
      const server = await startWorkerServer({
        servicePort: servicePortForWorker(workerInfo.parallelIndex),
        webappPort: webappPortForWorker(workerInfo.parallelIndex),
        previewPort,
      });
      try {
        await provide(server);
      } finally {
        await server.stop();
      }
    },
    { scope: "worker" },
  ],
  servicePort: [
    async ({ workerServer }, provide) => {
      await provide(workerServer.servicePort);
    },
    { scope: "worker" },
  ],
  baseURL: async ({ workerServer }, provide) => {
    await provide(workerServer.baseURL);
  },
  sameOriginOnly: [
    async ({ page, baseURL }, use) => {
      if (!baseURL)
        throw new Error("workerServer fixture must provide baseURL");
      const origin = new URL(baseURL).origin;
      const blocked: string[] = [];
      await page.route(
        (url) => url.origin !== origin,
        (route) => {
          blocked.push(route.request().url());
          return route.abort("blockedbyclient");
        },
      );
      await use();
      expect(blocked, "requests outside the webapp's origin").toEqual([]);
    },
    { auto: true },
  ],
  // Keeps each worker's isolated workspace small across tests so DOM size and
  // axe-core scans stay fast and no test inherits leftover tree items. Also
  // attaches worker writer-server output when a test fails.
  cleanupCreated: [
    async ({ page, servicePort, workerServer }, use, testInfo) => {
      const logCursor = workerServer.outputCursor();
      const pendingReads: Promise<void>[] = [];
      page.on("response", (res) => {
        if (
          res.request().method() !== "POST" ||
          (res.status() !== 200 && res.status() !== 201)
        ) {
          return;
        }
        let pathname: string;
        try {
          pathname = new URL(res.url()).pathname;
        } catch {
          return;
        }
        if (pathname !== "/api/v1/threads") {
          return;
        }
        let postData: unknown;
        try {
          postData = res.request().postDataJSON();
        } catch {
          postData = null;
        }
        const reqId = stringField(postData, "threadId");
        if (reqId) trackCreatedThread(page, reqId);
        // Idempotent findingId creation can return an existing thread id.
        pendingReads.push(
          res
            .json()
            .then((body: unknown) => {
              const resId = stringField(body, "id");
              if (resId) trackCreatedThread(page, resId);
            })
            .catch(() => {}),
        );
      });

      await use();
      await Promise.allSettled(pendingReads);

      if (testInfo.status !== testInfo.expectedStatus) {
        const serverOutput = workerServer.outputSince(logCursor).trim();
        if (serverOutput.length > 0) {
          await testInfo
            .attach("writer-server-output", {
              body: serverOutput,
              contentType: "text/plain",
            })
            .catch(() => {});
          console.error(
            `\n[writer-server:${servicePort}] output during failed test "${testInfo.title}":\n${serverOutput}`,
          );
        }
      }

      const serviceOrigin = `http://127.0.0.1:${servicePort}`;
      const threads = createdThreadsByPage.get(page);
      if (threads) {
        for (const id of threads) {
          await fetch(`${serviceOrigin}/api/v1/threads/${id}`, {
            method: "DELETE",
          }).catch(() => {});
        }
      }
      // Remove every remaining top-level folder or document in this worker's
      // isolated workspace (including conflict copies or restored items) so
      // the next test in this worker starts from a clean tree.
      try {
        const res = await fetch(`${serviceOrigin}/api/v1/workspace`);
        if (res.ok) {
          const body: unknown = await res.json();
          if (isWorkspaceResponse(body)) {
            for (const item of body.items) {
              if (item.parentId !== null) continue;
              const path =
                item.kind === "folder"
                  ? `/api/v1/folders/${item.id}`
                  : `/api/v1/documents/${item.id}`;
              await fetch(`${serviceOrigin}${path}`, {
                method: "DELETE",
              }).catch(() => {});
            }
          }
        }
      } catch {
        // Worker teardown handles any stopped service.
      }
    },
    { auto: true },
  ],
});

const wcagTags = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

// Checks the page as rendered against WCAG 2.2 AA in both themes, including
// contrast composed from the real fonts, layout, and overlapping surfaces.
export async function expectAccessible(page: Page) {
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    const { violations } = await new AxeBuilder({ page })
      .withTags(wcagTags)
      .analyze();
    expect(
      violations.map(({ id, nodes }) => ({
        id,
        targets: nodes.map((node) => node.target.join(" ")),
      })),
      `accessibility violations in the ${colorScheme} theme`,
    ).toEqual([]);
  }
  await page.emulateMedia({ colorScheme: null });
}

export { expect };
