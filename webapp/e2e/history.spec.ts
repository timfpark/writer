import type { Locator, Page } from "@playwright/test";
import { expect, expectAccessible, test, trackCreated } from "./fixtures";

function unique(label: string): string {
  return `${label} ${crypto.randomUUID().slice(0, 8)}`;
}

async function press(locator: Locator, hasTouch: boolean) {
  if (hasTouch) await locator.tap();
  else await locator.click();
}

function historyButton(page: Page): Locator {
  return page.getByRole("banner").getByRole("button", { name: /^History/ });
}

function surface(page: Page, title: string): Locator {
  return page.getByRole("textbox", { name: title });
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

function asObject(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null
    ? Object.fromEntries(Object.entries(value))
    : {};
}

function stringField(obj: Record<string, unknown>, key: string): string {
  const value = obj[key];
  return typeof value === "string" ? value : "";
}

async function readContent(
  page: Page,
  documentId: string,
): Promise<{ markdown: string; revision: string }> {
  const response = await page.request.get(
    `/api/v1/documents/${documentId}/content`,
  );
  expect(response.status()).toBe(200);
  const body = asObject(await response.json());
  return {
    markdown: stringField(body, "markdown"),
    revision: stringField(body, "revision"),
  };
}

async function storedContent(page: Page, documentId: string): Promise<string> {
  return (await readContent(page, documentId)).markdown;
}

async function updateContent(
  page: Page,
  documentId: string,
  markdown: string,
): Promise<void> {
  const { revision } = await readContent(page, documentId);
  expect(
    (
      await page.request.put(`/api/v1/documents/${documentId}/content`, {
        data: { markdown, baseRevision: revision },
      })
    ).status(),
  ).toBe(200);
}

async function findWorkspaceItemByTitle(
  page: Page,
  title: string,
): Promise<{ id: string; title: string } | undefined> {
  const response = await page.request.get("/api/v1/workspace");
  expect(response.status()).toBe(200);
  const body = asObject(await response.json());
  const rawItems = body["items"];
  if (!Array.isArray(rawItems)) return undefined;
  for (const entry of rawItems) {
    const item = asObject(entry);
    const itemTitle = stringField(item, "title");
    const itemId = stringField(item, "id");
    if (itemTitle === title && itemId) {
      return { id: itemId, title: itemTitle };
    }
  }
  return undefined;
}

async function openDocument(page: Page, documentId: string, title: string) {
  await page.goto(`/documents/${documentId}`);
  const editor = surface(page, title);
  await expect(editor).toBeVisible();
  return editor;
}

test("commits, compares versions, and restores both edited text and a deleted item", async ({
  page,
  hasTouch,
}) => {
  const chapterTitle = unique("Lighthouse Chapter");
  const notesTitle = unique("Harbor Notes");
  const initialChapter = "The brass lantern burned low above the wet stones.\n";
  const editedChapter =
    "The brass lantern burned bright above the quiet quay.\n";
  const workingChapter =
    "The brass lantern burned fierce above the quiet quay.\n";
  const notesBody = "Remember the northern foghorn sounds every two minutes.\n";

  const chapterId = await createDocument(page, chapterTitle, initialChapter);
  const notesId = await createDocument(page, notesTitle, notesBody);

  await openDocument(page, chapterId, chapterTitle);
  await expect(historyButton(page)).toHaveAccessibleName(
    "History (uncommitted changes)",
  );

  // Open History and commit the initial workspace.
  await press(historyButton(page), hasTouch);
  const history = page.getByRole("region", { name: "Workspace history" });
  await expect(history).toBeVisible();
  await expect(history.getByText("Uncommitted changes")).toBeVisible();
  await expectAccessible(page);

  const firstCommitMsg = unique("Initial harbor checkpoint");
  await history.getByLabel("Commit message").fill(firstCommitMsg);
  await press(
    history.getByRole("button", { name: "Commit", exact: true }),
    hasTouch,
  );
  await expect(
    history.getByText("Up to date with latest commit"),
  ).toBeVisible();
  await expect(
    history
      .getByRole("region", { name: "Commits" })
      .getByRole("button", { name: new RegExp(firstCommitMsg) }),
  ).toBeVisible();

  // Return to the editor, edit the chapter, delete the notes document, and commit again.
  await press(
    history.getByRole("button", { name: "Back to document" }),
    hasTouch,
  );
  await expect(history).toBeHidden();

  // Save an edited chapter and delete the notes document, then record a second commit.
  await updateContent(page, chapterId, editedChapter);
  expect(
    (await page.request.delete(`/api/v1/documents/${notesId}`)).status(),
  ).toBe(204);

  const secondCommitMsg = unique("Edited chapter and removed notes");
  expect(
    (
      await page.request.post("/api/v1/commits", {
        data: { message: secondCommitMsg },
      })
    ).status(),
  ).toBe(201);

  // Make one more uncommitted edit in the working state.
  await page.reload();
  const editor = surface(page, chapterTitle);
  await expect(editor).toContainText("burned bright");
  await updateContent(page, chapterId, workingChapter);
  await page.reload();
  await expect(surface(page, chapterTitle)).toContainText("burned fierce");

  // Reopen History, inspect the first commit read-only, compare it to working state and commit 2.
  await press(historyButton(page), hasTouch);
  await expect(history).toBeVisible();
  const commitsRegion = history.getByRole("region", { name: "Commits" });
  const detailsRegion = history.getByRole("region", { name: "Commit details" });

  await press(
    commitsRegion.getByRole("button", { name: new RegExp(firstCommitMsg) }),
    hasTouch,
  );
  await expect(detailsRegion).toContainText(
    "The brass lantern burned low above the wet stones.",
  );

  // Compare Commit 1 against Working state.
  await press(
    detailsRegion.getByRole("button", { name: "Compare", exact: true }),
    hasTouch,
  );
  const diffBox = detailsRegion.locator("[data-history-diff]");
  await expect(diffBox).toBeVisible();
  await expect(diffBox.locator("del").first()).toContainText("low");
  await expect(diffBox.locator("ins").first()).toContainText("fierce");
  await expectAccessible(page);

  // Switch Compare to -> Commit 2 to verify commit-to-commit diffing, then
  // back to Working state so we verify the diff updates right after restore.
  const compareToButton = detailsRegion.getByRole("button", {
    name: /Compare to/,
  });
  await press(compareToButton, hasTouch);
  const commit2Option = page.getByRole("option", {
    name: new RegExp(secondCommitMsg),
  });
  await press(commit2Option, hasTouch);
  await expect(diffBox.locator("ins").first()).toContainText("bright");

  await press(compareToButton, hasTouch);
  await press(page.getByRole("option", { name: "Working state" }), hasTouch);
  await expect(diffBox.locator("ins").first()).toContainText("fierce");

  // Restore the edited document from Commit 1 with confirmation.
  await press(
    detailsRegion.getByRole("button", { name: "Restore document" }),
    hasTouch,
  );
  const restoreDocDialog = page.getByRole("alertdialog");
  await expect(restoreDocDialog).toBeVisible();
  await expectAccessible(page);
  await press(
    restoreDocDialog.getByRole("button", { name: "Restore document" }),
    hasTouch,
  );
  await expect(restoreDocDialog).toBeHidden();
  await expect(history).toContainText(`Restored “${chapterTitle}”`);
  await expect(
    detailsRegion.getByText("No differences between these versions."),
  ).toBeVisible();

  // Recover the deleted notes document from Commit 1.
  await press(
    detailsRegion.getByRole("button", { name: new RegExp(notesTitle) }),
    hasTouch,
  );
  await expect(detailsRegion).toContainText("Deleted");
  await press(
    detailsRegion.getByRole("button", { name: "Recover document" }),
    hasTouch,
  );
  const recoverDialog = page.getByRole("alertdialog");
  await expect(recoverDialog).toBeVisible();
  await press(
    recoverDialog.getByRole("button", { name: "Recover document" }),
    hasTouch,
  );
  await expect(recoverDialog).toBeHidden();
  await expect(history).toContainText(`Recovered “${notesTitle}”`);

  // Verify the automatic pre-restore safety snapshot appears collapsed and expands.
  const snapshotToggle = commitsRegion
    .getByRole("button", { name: /automatic snapshot/ })
    .first();
  await expect(snapshotToggle).toBeVisible();
  await press(snapshotToggle, hasTouch);
  await expect(snapshotToggle).toHaveAttribute("aria-expanded", "true");

  // Close History and verify both restored text and recovered document are live.
  await press(
    history.getByRole("button", { name: "Back to document" }),
    hasTouch,
  );
  const liveEditor = surface(page, chapterTitle);
  await expect(liveEditor).toHaveText(
    "The brass lantern burned low above the wet stones.",
  );
  expect(await storedContent(page, notesId)).toBe(notesBody);

  // Verify restoring a different document keeps the open editor's undo history intact.
  if (!hasTouch) {
    await press(liveEditor, false);
    await page.keyboard.press("End");
    await page.keyboard.type(" Undo check.");
    await expect(liveEditor).toContainText("Undo check.");

    await updateContent(page, notesId, "Temporarily modified notes.\n");
    await press(historyButton(page), false);
    await expect(history).toBeVisible();
    await press(
      commitsRegion.getByRole("button", { name: new RegExp(firstCommitMsg) }),
      false,
    );
    await press(
      detailsRegion.getByRole("button", { name: new RegExp(notesTitle) }),
      false,
    );
    await press(
      detailsRegion.getByRole("button", { name: "Restore document" }),
      false,
    );
    await press(
      page
        .getByRole("alertdialog")
        .getByRole("button", { name: "Restore document" }),
      false,
    );
    await expect(page.getByRole("alertdialog")).toBeHidden();
    await press(
      history.getByRole("button", { name: "Back to document" }),
      false,
    );
    await expect(liveEditor).toContainText("Undo check.");
    await press(liveEditor, false);
    await page.keyboard.press("ControlOrMeta+z");
    await expect(liveEditor).toHaveText(
      "The brass lantern burned low above the wet stones.",
    );
  }
});

test("keeps unsaved changes recoverable on restore via pre-restore safety snapshot and ADR 0005 conflict recovery", async ({
  page,
  context,
  hasTouch,
}) => {
  const title = unique("Unsaved Recovery");
  const v1 = "Calm morning tide across the pier.\n";
  const v2 = "Afternoon squall rolling past the headland.\n";

  const docId = await createDocument(page, title, v1);
  const commit1Msg = unique("Morning tide");
  expect(
    (
      await page.request.post("/api/v1/commits", {
        data: { message: commit1Msg },
      })
    ).status(),
  ).toBe(201);

  // Path 1: Initiating tab has unsaved edits; pre-restore flush captures them in a safety snapshot.
  const editor = await openDocument(page, docId, title);
  await press(editor, hasTouch);
  await page.keyboard.press("End");
  await page.keyboard.type(" Unsaved harbor line.");

  // Immediately open History and restore Commit 1 before manual commit.
  await press(historyButton(page), hasTouch);
  const history = page.getByRole("region", { name: "Workspace history" });
  const commitsRegion = history.getByRole("region", { name: "Commits" });
  const detailsRegion = history.getByRole("region", { name: "Commit details" });

  await press(
    commitsRegion.getByRole("button", { name: new RegExp(commit1Msg) }),
    hasTouch,
  );
  await press(
    detailsRegion.getByRole("button", { name: "Restore document" }),
    hasTouch,
  );
  const dialog = page.getByRole("alertdialog");
  await press(
    dialog.getByRole("button", { name: "Restore document" }),
    hasTouch,
  );
  await expect(dialog).toBeHidden();

  // Verify the safety snapshot captured the unsaved text.
  const snapshotGroup = commitsRegion
    .getByRole("button", { name: /automatic snapshot/ })
    .first();
  await expect(snapshotGroup).toBeVisible();
  await press(snapshotGroup, hasTouch);
  await press(
    commitsRegion.getByRole("button", { name: /^Automatic snapshot/ }).first(),
    hasTouch,
  );
  await expect(detailsRegion).toContainText("Unsaved harbor line.");

  await press(
    history.getByRole("button", { name: "Back to document" }),
    hasTouch,
  );
  await expect(editor).toHaveText("Calm morning tide across the pier.");

  // Path 2: Another open tab holds unsaved changes when this tab restores;
  // ADR 0005 conflict recovery preserves both versions without discarding edits.
  await updateContent(page, docId, v2);
  const commit2Msg = unique("Afternoon squall");
  expect(
    (
      await page.request.post("/api/v1/commits", {
        data: { message: commit2Msg },
      })
    ).status(),
  ).toBe(201);

  const otherTab = await context.newPage();
  let conflictCopyId: string | null = null;
  try {
    const otherEditor = await openDocument(otherTab, docId, title);
    await expect(otherEditor).toContainText("Afternoon squall");

    // Hold otherTab's content PUT so its unsaved edit stays pending while Tab 1 restores.
    let holdPut = true;
    let releasePut: (() => void) | null = null;
    const heldPut = new Promise<void>((resolve) => {
      releasePut = resolve;
    });
    await otherTab.route(
      `**/api/v1/documents/${docId}/content`,
      async (route) => {
        if (holdPut && route.request().method() === "PUT") {
          await heldPut;
        }
        await route.continue();
      },
    );

    await press(otherEditor, hasTouch);
    await otherTab.keyboard.press("End");
    await otherTab.keyboard.type(" Second tab unsaved sentence.");

    // Tab 1 restores the document back to Commit 1 (v1).
    await page.reload();
    await expect(surface(page, title)).toContainText("Afternoon squall");
    await press(historyButton(page), hasTouch);
    await press(
      commitsRegion.getByRole("button", { name: new RegExp(commit1Msg) }),
      hasTouch,
    );
    await press(
      detailsRegion.getByRole("button", { name: "Restore document" }),
      hasTouch,
    );
    await press(
      page
        .getByRole("alertdialog")
        .getByRole("button", { name: "Restore document" }),
      hasTouch,
    );
    await expect(page.getByRole("alertdialog")).toBeHidden();

    // Release otherTab's save; 409 conflict triggers ADR 0005 recovery.
    holdPut = false;
    if (releasePut) (releasePut as () => void)();
    await otherTab.keyboard.press("ControlOrMeta+s");

    await expect(
      otherTab.getByText(/saved elsewhere.*saved your text here/),
    ).toBeVisible();
    await expect(otherEditor).toContainText("Second tab unsaved sentence.");

    // Verify the conflict copy exists holding v1 and track it for cleanup.
    const copy = await findWorkspaceItemByTitle(
      page,
      `${title} (saved elsewhere)`,
    );
    expect(copy).toBeDefined();
    if (copy) {
      conflictCopyId = copy.id;
      expect(await storedContent(page, copy.id)).toBe(v1);
    }
  } finally {
    await otherTab.close();
    if (conflictCopyId) {
      await page.request
        .delete(`/api/v1/documents/${conflictCopyId}`)
        .catch(() => {});
    }
  }
});

test("pages commits, restores the whole workspace, and works from the keyboard", async ({
  page,
  hasTouch,
}) => {
  test.skip(hasTouch, "keyboard shortcut flow runs on desktop viewports");

  const docTitle = unique("Paged Draft");
  const extraTitle = unique("Later Scene");
  const docId = await createDocument(page, docTitle, "Line 0.\n");

  const oldestMsg = unique("Checkpoint 01");
  expect(
    (
      await page.request.post("/api/v1/commits", {
        data: { message: oldestMsg },
      })
    ).status(),
  ).toBe(201);

  // Create 20 more commits (21 total > page size 20) so cursor pagination triggers.
  for (let i = 2; i <= 21; i += 1) {
    await updateContent(page, docId, `Line ${i}.\n`);
    expect(
      (
        await page.request.post("/api/v1/commits", {
          data: { message: `Batch commit ${i}` },
        })
      ).status(),
    ).toBe(201);
  }

  // Create an extra document after the oldest commit to verify whole-workspace restore removes it.
  const extraId = await createDocument(
    page,
    extraTitle,
    "Temporary extra scene.\n",
  );

  const editor = await openDocument(page, docId, docTitle);
  await expect(editor).toHaveText("Line 21.");

  // Open History with Mod+Shift+H.
  await page.keyboard.press("ControlOrMeta+Shift+h");
  const history = page.getByRole("region", { name: "Workspace history" });
  await expect(history).toBeVisible();
  const commitsRegion = history.getByRole("region", { name: "Commits" });

  // Page 1 has 20 commits; load page 2 via the opaque cursor button.
  const loadMore = commitsRegion.getByRole("button", {
    name: "Load older commits",
  });
  await expect(loadMore).toBeVisible();
  await loadMore.focus();
  await page.keyboard.press("Enter");

  const oldestButton = commitsRegion.getByRole("button", {
    name: new RegExp(oldestMsg),
  });
  await expect(oldestButton).toBeVisible();
  await oldestButton.focus();
  await page.keyboard.press("Enter");

  // Restore the whole workspace via keyboard.
  const detailsRegion = history.getByRole("region", { name: "Commit details" });
  const restoreWs = detailsRegion.getByRole("button", {
    name: "Restore workspace",
  });
  await restoreWs.focus();
  await page.keyboard.press("Enter");

  const dialog = page.getByRole("alertdialog");
  await expect(dialog).toBeVisible();
  const confirmWs = dialog.getByRole("button", { name: "Restore workspace" });
  await confirmWs.focus();
  await page.keyboard.press("Enter");
  await expect(dialog).toBeHidden();
  await expect(history).toContainText(`Restored workspace to “${oldestMsg}”`);
  await expectAccessible(page);

  // Close History with Escape and verify editor reloaded Line 0 and extra doc was removed.
  await page.keyboard.press("Escape");
  await expect(history).toBeHidden();
  await expect(editor).toHaveText("Line 0.");
  expect(
    (await page.request.get(`/api/v1/documents/${extraId}`)).status(),
  ).toBe(404);
});
