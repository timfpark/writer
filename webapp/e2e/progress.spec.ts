import type { Locator, Page } from "@playwright/test";
import { expect, expectAccessible, test, trackCreated } from "./fixtures";

function unique(label: string): string {
  return `${label} ${crypto.randomUUID().slice(0, 8)}`;
}

async function press(locator: Locator, hasTouch: boolean) {
  if (hasTouch) await locator.tap();
  else await locator.click();
}

function progressHeaderButton(page: Page): Locator {
  return page
    .getByRole("banner")
    .getByRole("button", { name: "Writing progress" });
}

function historyHeaderButton(page: Page): Locator {
  return page.getByRole("banner").getByRole("button", { name: /^History/ });
}

async function createFolder(
  page: Page,
  title: string,
  parentId: string | null = null,
): Promise<string> {
  const folderId = crypto.randomUUID();
  const response = await page.request.post("/api/v1/folders", {
    data: { folderId, parentId, beforeId: null, title },
  });
  expect(response.status()).toBe(201);
  trackCreated(page, "folder", folderId);
  return folderId;
}

async function createDocument(
  page: Page,
  title: string,
  markdown: string,
  parentId: string | null = null,
): Promise<string> {
  const documentId = crypto.randomUUID();
  const response = await page.request.post("/api/v1/documents", {
    data: { documentId, parentId, beforeId: null, title, markdown },
  });
  expect(response.status()).toBe(201);
  trackCreated(page, "document", documentId);
  return documentId;
}

function readRevision(body: unknown): string {
  if (typeof body !== "object" || body === null || !("revision" in body)) {
    return "";
  }
  const value = (body as { revision?: unknown }).revision;
  return typeof value === "string" ? value : "";
}

async function updateContent(
  page: Page,
  documentId: string,
  markdown: string,
): Promise<void> {
  const readResp = await page.request.get(
    `/api/v1/documents/${documentId}/content`,
  );
  expect(readResp.status()).toBe(200);
  const revision = readRevision(await readResp.json());
  expect(revision).not.toBe("");
  const putResp = await page.request.put(
    `/api/v1/documents/${documentId}/content`,
    {
      data: { markdown, baseRevision: revision },
    },
  );
  expect(putResp.status()).toBe(200);
}

async function commitWorkspace(page: Page, message: string): Promise<void> {
  const resp = await page.request.post("/api/v1/commits", {
    data: { message },
  });
  expect(resp.status()).toBe(201);
}

test("shows writing progress across folders, documents, rename, move, and deletion", async ({
  page,
  hasTouch,
}) => {
  const folderATitle = unique("Act One");
  const folderBTitle = unique("Act Two");
  const docInitialTitle = unique("Harbor Draft");
  const docRenamedTitle = unique("Harbor Final");
  const cutDocTitle = unique("Cut Notes");

  const folderAId = await createFolder(page, folderATitle);
  const folderBId = await createFolder(page, folderBTitle);
  // 4 words: Lantern, glowed, over, rocks
  const docId = await createDocument(
    page,
    docInitialTitle,
    "Lantern glowed over rocks.\n",
    folderAId,
  );
  // 2 words: Old, notes
  const cutDocId = await createDocument(
    page,
    cutDocTitle,
    "Old notes.\n",
    folderAId,
  );
  await commitWorkspace(page, unique("Seed progress baseline"));

  // Revise doc (+3 words: quiet, blue, sea; -1 word: rocks => 6 words total)
  await updateContent(page, docId, "Lantern glowed over quiet blue sea.\n");
  await commitWorkspace(page, unique("Revise harbor scene"));

  // Rename and move doc from Act One to Act Two without editing prose (0 words added/removed)
  expect(
    (
      await page.request.put(`/api/v1/documents/${docId}/title`, {
        data: { title: docRenamedTitle },
      })
    ).status(),
  ).toBe(200);
  expect(
    (
      await page.request.put(`/api/v1/documents/${docId}/position`, {
        data: { parentId: folderBId, beforeId: null },
      })
    ).status(),
  ).toBe(200);
  await commitWorkspace(page, unique("Rename and move harbor"));

  // Expand doc inside Act Two (+2 words: dawn, mist => 8 words total) and delete Cut Notes from Act One (-2 words)
  await updateContent(
    page,
    docId,
    "Lantern glowed over quiet blue sea dawn mist.\n",
  );
  expect(
    (await page.request.delete(`/api/v1/documents/${cutDocId}`)).status(),
  ).toBe(204);
  await commitWorkspace(page, unique("Expand and cut"));

  await page.goto(`/documents/${docId}`);
  await expect(
    page.getByRole("textbox", { name: docRenamedTitle }),
  ).toBeVisible();

  // Open History first and follow its link to Writing progress.
  await press(historyHeaderButton(page), hasTouch);
  const history = page.getByRole("region", { name: "Workspace history" });
  await expect(history).toBeVisible();
  await press(
    history.getByRole("button", { name: "Writing progress" }),
    hasTouch,
  );

  const progress = page.getByRole("region", { name: "Writing progress" });
  await expect(progress).toBeVisible();
  await expect(progressHeaderButton(page)).toHaveAttribute(
    "aria-pressed",
    "true",
  );

  // Breakdown lists renamed+moved doc, both folders, and the deleted doc.
  const itemsRegion = progress.getByRole("region", {
    name: "Documents and folders",
  });
  const docRow = itemsRegion.locator("tr", { hasText: docRenamedTitle });
  await expect(docRow).toBeVisible();
  await expect(docRow).toContainText("+9"); // 4 + 3 + 0 + 2
  await expect(docRow).toContainText("-1"); // -1
  await expect(docRow).toContainText("8"); // total 8 words

  const cutRow = itemsRegion.locator("tr", { hasText: cutDocTitle });
  await expect(cutRow).toBeVisible();
  await expect(cutRow).toContainText("Deleted");
  await expect(cutRow).toContainText("+2");
  await expect(cutRow).toContainText("-2");

  await expectAccessible(page);

  // Drill into the renamed+moved document and verify exact document-scoped totals & commits.
  await press(
    itemsRegion.getByRole("button", { name: new RegExp(docRenamedTitle) }),
    hasTouch,
  );
  const summary = progress.getByRole("region", { name: "Progress summary" });
  await expect(summary).toContainText("+9");
  await expect(summary).toContainText("-1");
  await expect(summary).toContainText("+8");

  // Switch to By commit grouping and check accessibility in that state too.
  await press(progress.getByRole("button", { name: "By commit" }), hasTouch);
  const overTime = progress.getByRole("region", { name: "Progress over time" });
  await expect(overTime.getByText("Commit breakdown")).toBeVisible();
  await expectAccessible(page);

  // Return to whole workspace and drill into Act Two folder rollup (+2 words, 8 total).
  await press(
    progress.getByRole("button", { name: "Whole workspace" }),
    hasTouch,
  );
  await press(
    itemsRegion.getByRole("button", { name: new RegExp(folderBTitle) }),
    hasTouch,
  );
  await expect(summary).toContainText("+2");
  await expect(summary).toContainText("8");

  // Return to the document.
  await press(
    progress.getByRole("button", { name: "Back to document" }),
    hasTouch,
  );
  await expect(progress).toBeHidden();
});
