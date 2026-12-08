import type { Locator, Page, ViewportSize } from "@playwright/test";
import { expect, expectAccessible, test, trackCreated } from "./fixtures";

function assistantDocked(viewport: ViewportSize | null): boolean {
  return (viewport?.width ?? 0) >= 1200;
}

async function press(locator: Locator, hasTouch: boolean) {
  if (hasTouch) await locator.tap();
  else await locator.click();
}

function unique(label: string): string {
  return `${label} ${crypto.randomUUID().slice(0, 8)}`;
}

function padFictionChapter(coreParagraphs: readonly string[]): string {
  const filler =
    'Salt wind pressed against the cedar shutters above the harbor slips while the tide crept up the stone pilings below the timber wharf. "Keep the ledger dry until the ferry clears the outer bar," Mara called from the doorway, tightening the wool scarf around her collar as gulls wheeled low over the breakwater.';
  const parts = [...coreParagraphs];
  while (
    parts.reduce((sum, p) => sum + p.split(/\s+/).filter(Boolean).length, 0) <
    430
  ) {
    parts.push(filler);
  }
  return `${parts.join("\n\n")}\n`;
}

function assistantToggle(page: Page): Locator {
  return page.getByRole("banner").getByRole("button", { name: /^Assistant/ });
}

function assistantPane(page: Page): Locator {
  return page.getByRole("complementary", { name: "Assistant" });
}

async function openAssistant(
  page: Page,
  viewport: ViewportSize | null,
  hasTouch: boolean,
) {
  const toggle = assistantToggle(page);
  await expect(toggle).toBeVisible();
  if ((await toggle.getAttribute("aria-pressed")) !== "true") {
    await press(toggle, hasTouch);
  }
  const pane = assistantPane(page);
  await expect(pane).toBeVisible();
  if (!assistantDocked(viewport)) {
    await expect(page.getByRole("dialog", { name: "Assistant" })).toBeVisible();
  }
}

test("Story notes, timeline, continuity contradictions, writer overrides, expanded view, and Chat sources", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const bookId = crypto.randomUUID();
  const ch1Id = crypto.randomUUID();
  const ch2Id = crypto.randomUUID();
  const bookTitle = unique("Salt Lantern Book");
  const ch1Title = unique("Chapter 1");
  const ch2Title = unique("Chapter 2");

  const folderRes = await page.request.post("/api/v1/folders", {
    data: {
      folderId: bookId,
      parentId: null,
      beforeId: null,
      title: bookTitle,
    },
  });
  expect(folderRes.status()).toBe(201);
  trackCreated(page, "folder", bookId);

  const ch1Md = padFictionChapter([
    "Monday morning broke grey over the harbor pier as Maren Lind reached the lockhouse.",
    "The brass lantern threw a pale green light through its green glass chimney.",
  ]);
  const ch1Res = await page.request.post("/api/v1/documents", {
    data: {
      documentId: ch1Id,
      parentId: bookId,
      beforeId: null,
      title: ch1Title,
      markdown: ch1Md,
    },
  });
  expect(ch1Res.status()).toBe(201);
  const ch1Json: unknown = await ch1Res.json();
  const ch1Revision =
    typeof ch1Json === "object" &&
    ch1Json !== null &&
    "revision" in ch1Json &&
    typeof ch1Json.revision === "string"
      ? ch1Json.revision
      : "";
  expect(ch1Revision).not.toBe("");

  const ch2Md = padFictionChapter([
    "Tuesday afternoon arrived with salt spray sweeping across the stone quay.",
    "The brass lantern threw a cold blue light through its blue glass chimney.",
  ]);
  const ch2Res = await page.request.post("/api/v1/documents", {
    data: {
      documentId: ch2Id,
      parentId: bookId,
      beforeId: null,
      title: ch2Title,
      markdown: ch2Md,
    },
  });
  expect(ch2Res.status()).toBe(201);

  // Settle both chapters so Story notes, Timeline, and Continuity run cleanly.
  expect(
    (
      await page.request.post(`/api/v1/documents/${ch1Id}/settlements`)
    ).status(),
  ).toBe(200);
  expect(
    (
      await page.request.post(`/api/v1/documents/${ch2Id}/settlements`)
    ).status(),
  ).toBe(200);

  // Open Chapter 2 and verify Reference tab lists Story notes & Timeline with citations.
  await page.goto(`/documents/${ch2Id}`);
  await expect(page.getByRole("textbox", { name: ch2Title })).toBeVisible();

  await openAssistant(page, viewport, hasTouch);
  const pane = assistantPane(page);
  await press(pane.getByRole("tab", { name: /^Reference/ }), hasTouch);

  await expect(
    pane.getByRole("heading", { name: "Brass Lantern" }),
  ).toBeVisible({
    timeout: 15_000,
  });
  await expect(pane.getByText("Conflict", { exact: true })).toBeVisible({
    timeout: 15_000,
  });
  await expectAccessible(page);

  // Switch to Timeline section and verify both chapters' timeline entries appear.
  await press(pane.getByRole("button", { name: /^Timeline/ }), hasTouch);
  await expect(
    pane.getByRole("heading", { name: "Monday morning" }),
  ).toBeVisible({ timeout: 15_000 });
  await expect(
    pane.getByRole("heading", { name: "Tuesday afternoon" }),
  ).toBeVisible({ timeout: 15_000 });

  // Expand full-width Reference view in the center region and verify focus moves
  // to Back to document on open and back to the writing editor on close.
  await press(pane.getByRole("button", { name: /^Story notes/ }), hasTouch);
  await press(pane.getByRole("button", { name: "Expand" }), hasTouch);
  const expanded = page.getByRole("region", { name: "Expanded story notes" });
  await expect(expanded).toBeVisible();
  const backButton = expanded.getByRole("button", { name: "Back to document" });
  await expect(backButton).toBeFocused();
  await expect(expanded.getByRole("table")).toBeVisible();
  await expect(
    expanded.getByRole("cell", { name: "Brass Lantern", exact: true }),
  ).toBeVisible();
  await expectAccessible(page);

  await press(backButton, hasTouch);
  await expect(expanded).toBeHidden();
  const editor = page.getByRole("textbox", { name: ch2Title });
  await expect(editor).toBeVisible();
  await expect(editor).toBeFocused();

  // Check Findings tab on Chapter 2: planted Brass Lantern contradiction cites BOTH chapters!
  await openAssistant(page, viewport, hasTouch);
  await press(pane.getByRole("tab", { name: /^Findings/ }), hasTouch);
  await expect(pane.getByText("Continuity check", { exact: true })).toBeVisible(
    {
      timeout: 15_000,
    },
  );
  await expect(
    pane.getByRole("button", {
      name: new RegExp(`Compare with ${ch1Title}`),
    }),
  ).toBeVisible();

  // Edit Brass Lantern in Reference to blue glass (`Save` -> `Edited by you`),
  // verify it clears Chapter 2's continuity flag and survives a fresh re-extraction!
  await press(pane.getByRole("tab", { name: /^Reference/ }), hasTouch);
  const lanternCard = pane
    .locator("li")
    .filter({ has: page.getByRole("heading", { name: "Brass Lantern" }) })
    .first();
  await press(lanternCard.getByRole("button", { name: "Edit" }), hasTouch);
  await lanternCard
    .getByRole("textbox", { name: "Fact" })
    .fill("blue glass lantern");
  await press(lanternCard.getByRole("button", { name: "Save" }), hasTouch);
  await expect(
    lanternCard.getByText("Edited by you", { exact: true }),
  ).toBeVisible();

  // Chapter 2's Brass Lantern continuity flag clears after the override re-evaluation.
  await press(pane.getByRole("tab", { name: /^Findings/ }), hasTouch);
  await expect(pane.getByText("Continuity check", { exact: true })).toBeHidden({
    timeout: 15_000,
  });

  // Make a new edit to Chapter 1 and re-settle it so a fresh extraction runs,
  // then reload and verify the writer's `Edited by you` correction survived extraction!
  const ch1EditedRes = await page.request.put(
    `/api/v1/documents/${ch1Id}/content`,
    {
      data: {
        markdown: `${ch1Md}\nWednesday dawn brought calm water inside the outer stone breakwater.\n`,
        baseRevision: ch1Revision,
      },
    },
  );
  expect(ch1EditedRes.status()).toBe(200);
  expect(
    (
      await page.request.post(`/api/v1/documents/${ch1Id}/settlements`)
    ).status(),
  ).toBe(200);

  // Wait for the fresh extraction to land (Wednesday dawn appears in Timeline),
  // then reload and confirm Brass Lantern kept its `Edited by you` override.
  await press(pane.getByRole("tab", { name: /^Reference/ }), hasTouch);
  await press(pane.getByRole("button", { name: /^Timeline/ }), hasTouch);
  await expect(
    pane.getByRole("heading", { name: "Wednesday dawn" }),
  ).toBeVisible({ timeout: 15_000 });

  await page.reload();
  await expect(page.getByRole("textbox", { name: ch2Title })).toBeVisible();
  await openAssistant(page, viewport, hasTouch);
  await press(pane.getByRole("tab", { name: /^Reference/ }), hasTouch);
  const reloadedLanternCard = pane
    .locator("li")
    .filter({ has: page.getByRole("heading", { name: "Brass Lantern" }) })
    .first();
  await expect(
    reloadedLanternCard.getByText("Edited by you", { exact: true }),
  ).toBeVisible({ timeout: 15_000 });
  await expect(
    reloadedLanternCard.getByText("blue glass lantern"),
  ).toBeVisible();

  // Switch to Chat tab: reading summary lists Story notes & Timeline, and
  // sending a message lists them in `What it read`.
  await press(pane.getByRole("tab", { name: /^Chat/ }), hasTouch);
  await expect(pane.getByText(/Story notes.*Timeline/)).toBeVisible();
  const input = pane.getByRole("textbox", { name: "Message the assistant" });
  await input.fill("Does the lantern detail stay consistent?");
  await press(pane.getByRole("button", { name: "Send" }), hasTouch);

  const audit = pane
    .locator("details")
    .filter({ hasText: "What it read" })
    .last();
  await expect(audit).toBeVisible({ timeout: 15_000 });
  await press(audit.locator("summary"), hasTouch);
  await expect(audit.getByText(/Story notes/)).toBeVisible();
  await expect(audit.getByText(/Timeline/)).toBeVisible();

  // Exercise Revert to extracted -> Conflict returns and Chapter 2's continuity flag returns!
  await press(pane.getByRole("tab", { name: /^Reference/ }), hasTouch);
  const revertCard = pane
    .locator("li")
    .filter({ has: page.getByRole("heading", { name: "Brass Lantern" }) })
    .first();
  await press(
    revertCard.getByRole("button", { name: "Revert to extracted" }),
    hasTouch,
  );
  await expect(revertCard.getByText("Conflict", { exact: true })).toBeVisible({
    timeout: 15_000,
  });
  await press(pane.getByRole("tab", { name: /^Findings/ }), hasTouch);
  await expect(pane.getByText("Continuity check", { exact: true })).toBeVisible(
    { timeout: 15_000 },
  );

  // Exercise Delete -> Brass Lantern is suppressed and Chapter 2's continuity flag clears!
  await press(pane.getByRole("tab", { name: /^Reference/ }), hasTouch);
  const deleteCard = pane
    .locator("li")
    .filter({ has: page.getByRole("heading", { name: "Brass Lantern" }) })
    .first();
  await press(deleteCard.getByRole("button", { name: "Delete" }), hasTouch);
  await expect(pane.getByRole("heading", { name: "Brass Lantern" })).toBeHidden(
    { timeout: 15_000 },
  );
  await press(pane.getByRole("tab", { name: /^Findings/ }), hasTouch);
  await expect(pane.getByText("Continuity check", { exact: true })).toBeHidden({
    timeout: 15_000,
  });
});
