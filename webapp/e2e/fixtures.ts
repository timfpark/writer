import { AxeBuilder } from "@axe-core/playwright";
import { test as base, expect, type Page } from "@playwright/test";

type CreatedKind = "thread" | "document" | "folder";

interface CreatedItems {
  thread: Set<string>;
  document: Set<string>;
  folder: Set<string>;
}

const createdByPage = new WeakMap<Page, CreatedItems>();

function createdFor(page: Page): CreatedItems {
  let items = createdByPage.get(page);
  if (!items) {
    items = { thread: new Set(), document: new Set(), folder: new Set() };
    createdByPage.set(page, items);
  }
  return items;
}

// Records a document, folder, or thread created via page.request so the test's
// teardown removes it from the shared e2e service without touching other tests'
// data. Items created through the browser page are tracked automatically.
export function trackCreated(page: Page, kind: CreatedKind, id: string) {
  createdFor(page)[kind].add(id);
}

function stringField(value: unknown, key: string): string | null {
  if (typeof value !== "object" || value === null) {
    return null;
  }
  const field: unknown = Reflect.get(value, key);
  return typeof field === "string" ? field : null;
}

// Fails any test whose page requests something outside the webapp's origin,
// and stops the request, so runs need no network beyond loopback and the
// webapp's rule against other origins holds in real browsers.
export const test = base.extend<{
  sameOriginOnly: void;
  cleanupAfterTest: boolean;
  cleanupCreated: void;
}>({
  sameOriginOnly: [
    async ({ page, baseURL }, use) => {
      if (!baseURL) throw new Error("playwright.config.ts must set baseURL");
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
  cleanupAfterTest: [true, { option: true }],
  // Keeps the shared e2e workspace small across all projects so DOM size and
  // axe-core scans stay fast instead of growing across every test in the run.
  cleanupCreated: [
    async ({ page, cleanupAfterTest }, use) => {
      if (!cleanupAfterTest) {
        await use();
        return;
      }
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
        let postData: unknown;
        try {
          postData = res.request().postDataJSON();
        } catch {
          postData = null;
        }
        if (pathname === "/api/v1/documents") {
          const id = stringField(postData, "documentId");
          if (id) trackCreated(page, "document", id);
        } else if (pathname === "/api/v1/folders") {
          const id = stringField(postData, "folderId");
          if (id) trackCreated(page, "folder", id);
        } else if (pathname === "/api/v1/threads") {
          const reqId = stringField(postData, "threadId");
          if (reqId) trackCreated(page, "thread", reqId);
          // Idempotent findingId creation can return an existing thread id.
          pendingReads.push(
            res
              .json()
              .then((body: unknown) => {
                const resId = stringField(body, "id");
                if (resId) trackCreated(page, "thread", resId);
              })
              .catch(() => {}),
          );
        }
      });

      await use();
      await Promise.allSettled(pendingReads);

      const items = createdByPage.get(page);
      if (!items) return;
      for (const id of items.thread) {
        await page.request.delete(`/api/v1/threads/${id}`).catch(() => {});
      }
      for (const id of items.document) {
        await page.request.delete(`/api/v1/documents/${id}`).catch(() => {});
      }
      for (const id of [...items.folder].reverse()) {
        await page.request.delete(`/api/v1/folders/${id}`).catch(() => {});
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
