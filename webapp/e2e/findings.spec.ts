import type { Locator, Page, ViewportSize } from "@playwright/test";
import { expect, expectAccessible, test } from "./fixtures";
import { writeDocumentFile } from "./outside.js";

function assistantDocked(viewport: ViewportSize | null): boolean {
  return (viewport?.width ?? 0) >= 1200;
}

async function press(locator: Locator, hasTouch: boolean) {
  if (hasTouch) await locator.tap();
  else await locator.click();
}

async function moveCaretToEnd(paragraph: Locator, hasTouch: boolean) {
  await press(paragraph, hasTouch);
  await paragraph.evaluate((node) => {
    const range = document.createRange();
    range.selectNodeContents(node);
    range.collapse(false);
    const sel = globalThis.getSelection();
    sel?.removeAllRanges();
    sel?.addRange(range);
  });
}

function unique(label: string): string {
  return `${label} ${crypto.randomUUID().slice(0, 8)}`;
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

async function closeAssistant(
  page: Page,
  viewport: ViewportSize | null,
  hasTouch: boolean,
) {
  if (assistantDocked(viewport)) {
    await press(assistantToggle(page), hasTouch);
  } else if (await assistantPane(page).isVisible()) {
    await assistantPane(page).focus();
    await page.keyboard.press("Escape");
  }
  await expect(assistantPane(page)).toBeHidden();
}

async function openFindingsTab(
  page: Page,
  viewport: ViewportSize | null,
  hasTouch: boolean,
) {
  await openAssistant(page, viewport, hasTouch);
  const tab = assistantPane(page).getByRole("tab", { name: /^Findings/ });
  await press(tab, hasTouch);
  await expect(tab).toHaveAttribute("aria-selected", "true");
}

async function createDocument(
  page: Page,
  title: string,
  markdown: string,
): Promise<string> {
  const documentId = crypto.randomUUID();
  const created = await page.request.post("/api/v1/documents", {
    data: { documentId, parentId: null, beforeId: null, title, markdown },
  });
  expect(created.status()).toBe(201);
  return documentId;
}

async function activePauseWindowMs(page: Page): Promise<number> {
  const res = await page.request.get("/api/v1/pair-writer");
  expect(res.status()).toBe(200);
  const body: unknown = await res.json();
  if (
    typeof body === "object" &&
    body !== null &&
    "power" in body &&
    typeof body.power === "object" &&
    body.power !== null &&
    "pauseWindowMs" in body.power &&
    typeof body.power.pauseWindowMs === "number"
  ) {
    return body.power.pauseWindowMs;
  }
  throw new Error("pair-writer response missing power.pauseWindowMs");
}

// Clean synthetic fiction prose (>160 words) used to keep test drafts past
// ADR 0011's 150-word structural quietness floor without triggering extra
// scripted pause rules.
const CLEAN_FICTION_PADDING = [
  "Salt spray drifted over weathered oak posts while an evening tide ebbed past granite steps below the lighthouse.",
  "Inside the watchtower room, Jonah sorted brass charts beside a tin mug of warm tea and coiled hemp rope.",
  "Beyond the outer point, a solitary ferry horn echoed across dark waves before fading into quiet November drizzle.",
  "Dry floorboards creaked under heavy boots as Nora checked the iron latch, trimmed spare wicks, and folded wool coats.",
  "Down along the slipway, empty baskets leaned beneath brick arches while gulls wheeled lazily over wet mooring chains.",
  "Along the narrow breakwater, gray swells lapped against mossy boulders as dusk settled over distant timber boathouses.",
  "Near the harbor shed, cold mist clung to copper rivets, canvas sails, and stacked cedar oars awaiting dawn.",
  "Out across the channel, red marker lights blinked steadily above shallow shoals where fishing sloops anchored overnight.",
  "Under arched rafters, dry pine kindling crackled inside an iron stove while rainwater drummed steadily along slate eaves.",
].join("\n\n");

test("shows all five pause agents across two scenes, highlights on select, opens What it read snapshot, restores on reload without a model call, drops externally edited quotes, and keeps dismissals", async ({
  page,
  viewport,
  hasTouch,
  servicePort,
}) => {
  const title = unique("Five Agents Draft");
  const pWeak =
    '"Keep the lamp low until the ferry clears," Mara said while the harbor felt very dark beneath the low pier.';
  const pClarity = "Mara paused at the dock before she told her to wait.";
  const pQuestion = "She never told the keeper where the brass key lay.";
  const pPov = "Tom walked along the seawall and opens the rusted gate.";
  const pRepetition =
    "Cold lantern light spilled from the lantern along the quay.";

  const initialMarkdown =
    [
      "## Scene One",
      pWeak,
      pClarity,
      pQuestion,
      "## Scene Two",
      pPov,
      pRepetition,
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n";

  const documentId = await createDocument(page, title, initialMarkdown);

  let reviewRequests = 0;
  page.on("request", (req) => {
    if (
      req.method() === "POST" &&
      req.url().includes(`/api/v1/documents/${documentId}/reviews`)
    ) {
      reviewRequests += 1;
    }
  });

  await page.goto(`/documents/${documentId}`);
  const editor = page.getByRole("textbox", { name: title });
  await expect(editor).toBeVisible();

  // Collapse assistant to verify underlines and badge while collapsed.
  if (assistantDocked(viewport)) {
    await closeAssistant(page, viewport, hasTouch);
  }

  // Edit all five target paragraphs continuously faster than the pause window -> zero reviews.
  const paragraphs = editor.locator("p");
  for (let i = 0; i < 5; i += 1) {
    await moveCaretToEnd(paragraphs.nth(i), hasTouch);
    await page.keyboard.type(" ");
  }
  expect(reviewRequests).toBe(0);

  // Pause past the pause window -> 1 SSE review returns all 5 pause agents across 2 scenes!
  const underlines = editor.locator(".writer-finding-underline");
  await expect(underlines).toHaveCount(5, { timeout: 12_000 });
  expect(reviewRequests).toBe(1);
  await expect(assistantToggle(page)).toHaveAccessibleName(
    "Assistant, 5 findings",
  );
  await expectAccessible(page);

  // Open Findings tab and verify all 5 agents backlog 35 ships are shown.
  await openFindingsTab(page, viewport, hasTouch);
  const list = assistantPane(page).getByRole("list", { name: "Findings" });
  const cards = list.locator(":scope > li");
  await expect(cards).toHaveCount(5);

  for (const agentName of [
    "Weak prose",
    "Clarity",
    "Open questions",
    "Point of view and tense",
    "Repetition",
  ]) {
    await expect(list.getByText(agentName, { exact: true })).toBeVisible();
  }

  // Selecting each finding highlights its passage underline in the editor.
  for (let i = 0; i < 5; i += 1) {
    await openFindingsTab(page, viewport, hasTouch);
    const card = cards.nth(i);
    await press(card.locator("button").first(), hasTouch);
    await expect(editor.locator(".writer-finding-selected")).toHaveCount(1);
  }

  // What it read disclosure opens the verbatim document snapshot via GET /api/v1/snapshots/{snapshotId}.
  await openFindingsTab(page, viewport, hasTouch);
  const firstCard = cards.first();
  await press(firstCard.getByText("What it read"), hasTouch);
  await expect(
    firstCard.getByText(/Trigger: Short typing pause/),
  ).toBeVisible();
  await expect(
    firstCard.getByText(/Model: scripted-pair-writer/),
  ).toBeVisible();
  await press(
    firstCard.getByRole("button", { name: new RegExp(title) }),
    hasTouch,
  );
  await expect(
    page.getByRole("button", { name: "Back to current draft" }),
  ).toBeVisible();
  await expect(page.locator("[data-readonly-source]")).toContainText(
    "harbor felt very dark",
  );
  await expectAccessible(page);
  await page.keyboard.press("Escape");
  await expect(editor).toBeVisible();

  // Save current edits so disk matches, then dismiss the first finding (Weak prose).
  await page.keyboard.press("ControlOrMeta+s");
  await expect(
    page.getByRole("banner").getByText("Saved", { exact: true }),
  ).toBeVisible({ timeout: 10_000 });

  await openFindingsTab(page, viewport, hasTouch);
  const dismissResponse = page.waitForResponse(
    (res) =>
      res.request().method() === "POST" &&
      res.url().includes(`/api/v1/documents/${documentId}/dismissals`) &&
      res.ok(),
  );
  await press(cards.first().getByRole("button", { name: "Dismiss" }), hasTouch);
  await dismissResponse;
  await expect(cards).toHaveCount(4);
  await expect(underlines).toHaveCount(4);

  // Edit the file outside Writer, changing the POV-tense paragraph's quote
  // while leaving the remaining 3 active quotes verbatim.
  const modifiedExternally = initialMarkdown.replace(
    pPov,
    "Tom walked along the seawall and pushed open the iron gate.",
  );
  writeDocumentFile(servicePort, documentId, modifiedExternally);

  // Reload the page and verify ZERO model review calls happen while the 3
  // surviving findings restore, the dismissed one stays dismissed, and the
  // externally edited one is dropped!
  const pauseWindowMs = await activePauseWindowMs(page);
  const reviewsBeforeReload = reviewRequests;
  await page.reload();
  await expect(editor).toBeVisible();
  await expect(underlines).toHaveCount(3, { timeout: 10_000 });
  await page.waitForTimeout(pauseWindowMs + 150);
  expect(reviewRequests).toBe(reviewsBeforeReload);

  await openFindingsTab(page, viewport, hasTouch);
  await expect(cards).toHaveCount(3);
  await expect(list.getByText("Weak prose", { exact: true })).toHaveCount(0);
  await expect(
    list.getByText("Point of view and tense", { exact: true }),
  ).toHaveCount(0);
  await expect(list.getByText("Clarity", { exact: true })).toBeVisible();
  await expect(list.getByText("Open questions", { exact: true })).toBeVisible();
  await expect(list.getByText("Repetition", { exact: true })).toBeVisible();
  await expectAccessible(page);
});

test("enforces single-scene density cap of 3, filters categories, and opens Findings from underline click", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const title = unique("Capped Draft");
  const documentId = await createDocument(
    page,
    title,
    [
      "The harbor felt very dark beneath the low pier.",
      "Mara paused at the dock before she told her to wait.",
      "She never told the keeper where the brass key lay.",
      "Tom walked along the seawall and opens the rusted gate.",
      "Cold lantern light spilled from the lantern along the quay.",
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n",
  );

  await page.goto(`/documents/${documentId}`);
  const editor = page.getByRole("textbox", { name: title });
  await expect(editor).toBeVisible();

  if (assistantDocked(viewport)) {
    await closeAssistant(page, viewport, hasTouch);
  }

  const paragraphs = editor.locator("p");
  for (let i = 0; i < 5; i += 1) {
    await moveCaretToEnd(paragraphs.nth(i), hasTouch);
    await page.keyboard.type(" ");
  }

  // Single scene with 5 candidates is capped at ADR 0011's 3-per-scene cap.
  const underlines = editor.locator(".writer-finding-underline");
  await expect(underlines).toHaveCount(3, { timeout: 12_000 });
  await expect(assistantToggle(page)).toHaveAccessibleName(
    "Assistant, 3 findings",
  );

  // Clicking an underline opens Findings with that finding selected.
  await press(underlines.first(), hasTouch);
  await expect(assistantPane(page)).toBeVisible();
  await expect(
    assistantPane(page).getByRole("tab", { name: /^Findings/ }),
  ).toHaveAttribute("aria-selected", "true");
  const cards = assistantPane(page)
    .getByRole("list", { name: "Findings" })
    .locator(":scope > li");
  await expect(cards).toHaveCount(3);
  await expect(cards.first()).toHaveAttribute("data-selected", "true");

  // Category filters narrow cleanly.
  await press(
    assistantPane(page).getByRole("button", { name: /^Questions/ }),
    hasTouch,
  );
  await expect(cards).toHaveCount(0);
  await expect(
    assistantPane(page).getByText("No findings in this category."),
  ).toBeVisible();
  await press(
    assistantPane(page).getByRole("button", { name: /^All/ }),
    hasTouch,
  );
  await expect(cards).toHaveCount(3);
  await expectAccessible(page);
});

test("holds underlines when typing elsewhere and cancels review when editing the reviewed paragraph", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const title = unique("Trigger Draft");
  const documentId = await createDocument(
    page,
    title,
    [
      "The harbor felt very dark tonight.",
      "Cold rain ticked against the glass.",
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n",
  );

  const resolvers: Array<() => void> = [];
  let reviewStarts = 0;
  let abortedCount = 0;

  page.on("requestfailed", (req) => {
    if (req.url().includes(`/api/v1/documents/${documentId}/reviews`)) {
      abortedCount += 1;
    }
  });

  await page.route(
    `**/api/v1/documents/${documentId}/reviews`,
    async (route) => {
      if (route.request().method() !== "POST") {
        await route.continue();
        return;
      }
      let release!: () => void;
      const gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      resolvers.push(release);
      reviewStarts += 1;
      const response = await route.fetch();
      await gate;
      await route.fulfill({ response }).catch(() => {});
    },
  );

  await page.goto(`/documents/${documentId}`);
  const editor = page.getByRole("textbox", { name: title });
  await expect(editor).toBeVisible();
  const paragraphs = editor.locator("p");

  // Case A: edit paragraph 1, pause -> review #1 starts in flight.
  await moveCaretToEnd(paragraphs.nth(0), hasTouch);
  await page.keyboard.type(" Still.");

  await expect.poll(() => reviewStarts, { timeout: 10_000 }).toBe(1);

  // While review #1 is in flight, type in paragraph 2 -> review #1 is NOT cancelled.
  await moveCaretToEnd(paragraphs.nth(1), hasTouch);
  await page.keyboard.type(" Wind rose.");
  expect(abortedCount).toBe(0);

  // Release review #1 while we keep typing in paragraph 2 -> underlines stay HELD.
  const review1Response = page.waitForResponse(
    (res) =>
      res.request().method() === "POST" &&
      res.url().includes(`/api/v1/documents/${documentId}/reviews`),
  );
  resolvers.shift()?.();
  await (await review1Response).finished();
  await page.keyboard.type(" Fog.");
  await expect(editor.locator(".writer-finding-underline")).toHaveCount(0);

  // Pause -> held underlines from review #1 appear at the pause, and review #2 starts for paragraph 2.
  await expect(editor.locator(".writer-finding-underline")).toHaveCount(1, {
    timeout: 10_000,
  });
  await expect.poll(() => reviewStarts, { timeout: 10_000 }).toBe(2);
  const review2Response = page.waitForResponse(
    (res) =>
      res.request().method() === "POST" &&
      res.url().includes(`/api/v1/documents/${documentId}/reviews`),
  );
  resolvers.shift()?.();
  await (await review2Response).finished();

  // Case B: edit paragraph 1 again -> pause -> review #3 starts for paragraph 1.
  await moveCaretToEnd(paragraphs.nth(0), hasTouch);
  await page.keyboard.type(" Very cold.");
  await expect.poll(() => reviewStarts, { timeout: 10_000 }).toBe(3);

  // Type INSIDE paragraph 1 -> cancels review #3!
  await page.keyboard.type(" Now.");
  await expect
    .poll(() => abortedCount, { timeout: 5_000 })
    .toBeGreaterThanOrEqual(1);
  resolvers.shift()?.();
  await expect.poll(() => reviewStarts, { timeout: 10_000 }).toBe(4);
  resolvers.shift()?.();
  await expect(editor.locator(".writer-finding-underline")).toHaveCount(1, {
    timeout: 10_000,
  });
  if (assistantDocked(viewport)) {
    await expectAccessible(page);
  }
});

test("marks edited passages Passage changed until next pause review and deletes findings when passages are deleted", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const title = unique("Lifecycle Draft");
  const documentId = await createDocument(
    page,
    title,
    [
      "The harbor felt very dark beneath the low pier.",
      "She never told anyone about the sealed letter.",
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n",
  );

  await page.goto(`/documents/${documentId}`);
  const editor = page.getByRole("textbox", { name: title });
  await expect(editor).toBeVisible();

  const paragraphs = editor.locator("p");
  await moveCaretToEnd(paragraphs.nth(0), hasTouch);
  await page.keyboard.type(" ");
  await moveCaretToEnd(paragraphs.nth(1), hasTouch);
  await page.keyboard.type(" ");

  const underlines = editor.locator(".writer-finding-underline");
  await expect(underlines).toHaveCount(2, { timeout: 10_000 });
  await openFindingsTab(page, viewport, hasTouch);
  const cards = assistantPane(page)
    .getByRole("list", { name: "Findings" })
    .locator(":scope > li");
  await expect(cards).toHaveCount(2);

  // Edit inside the first underlined passage ("very dark") -> underline drops
  // immediately and card shows "Passage changed" with ONLY Dismiss. Hold the
  // next pause review until the "Passage changed" assertions and accessibility
  // scan finish so the 500 ms scripted pause window cannot clear the card
  // before overlaid panes finish opening under load.
  let releaseNextReview!: () => void;
  const nextReviewGate = new Promise<void>((resolve) => {
    releaseNextReview = resolve;
  });
  await page.route(
    `**/api/v1/documents/${documentId}/reviews`,
    async (route) => {
      if (route.request().method() !== "POST") {
        await route.continue();
        return;
      }
      const response = await route.fetch();
      await nextReviewGate;
      await route.fulfill({ response }).catch(() => {});
    },
  );
  if (!assistantDocked(viewport)) {
    await closeAssistant(page, viewport, hasTouch);
  }
  const weakUnderline = editor
    .locator('.writer-finding-underline[data-finding-style="prose"]')
    .first();
  if (assistantDocked(viewport) && !hasTouch) {
    // Desktop keeps the assistant docked without stealing focus, so clicking
    // the underline exercises real pointer caret placement inside a finding.
    await weakUnderline.click();
  } else {
    // Overlaid/touch layouts open the assistant overlay on underline tap
    // (covered by the underline-click test above), so place the caret directly.
    await editor.focus();
    await weakUnderline.evaluate((node) => {
      const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
      const textNode = walker.nextNode();
      if (!textNode || !textNode.textContent) {
        throw new Error("expected text node inside finding underline");
      }
      const range = document.createRange();
      range.setStart(textNode, Math.floor(textNode.textContent.length / 2));
      range.collapse(true);
      const sel = globalThis.getSelection();
      sel?.removeAllRanges();
      sel?.addRange(range);
    });
  }
  await page.keyboard.type("X");
  await expect(underlines).toHaveCount(1);

  await openFindingsTab(page, viewport, hasTouch);
  const changedCard = cards.filter({ hasText: "Passage changed" });
  await expect(changedCard).toHaveCount(1);
  await expect(
    changedCard.getByRole("button", { name: "Dismiss" }),
  ).toBeVisible();
  await expect(
    changedCard.getByRole("button", { name: /in Chat/ }),
  ).toHaveCount(0);
  await expectAccessible(page);

  // Release the held review -> next pause review clears the changed card.
  releaseNextReview();
  await page.unroute(`**/api/v1/documents/${documentId}/reviews`);
  await expect(changedCard).toHaveCount(0, { timeout: 10_000 });

  // Delete the second paragraph's flagged passage completely -> finding removes
  // quietly, announces removal, and deletes on the service via DELETE /findings/{id}.
  if (!assistantDocked(viewport)) {
    await closeAssistant(page, viewport, hasTouch);
  }
  await editor.focus();
  await paragraphs.nth(1).evaluate((node) => {
    const range = document.createRange();
    range.selectNodeContents(node);
    const sel = globalThis.getSelection();
    sel?.removeAllRanges();
    sel?.addRange(range);
  });
  await page.keyboard.press("Backspace");

  await expect(
    page
      .locator('output[aria-live="polite"]')
      .filter({ hasText: /Removed .*finding.* deleted passage/i }),
  ).toHaveCount(1, { timeout: 5_000 });
  await expect(
    editor.locator('.writer-finding-underline[data-finding-style="question"]'),
  ).toHaveCount(0);
});

test("navigates findings with F8 and Shift+F8, focuses actions with F6, and resumes the same handoff thread across reload", async ({
  page,
  viewport,
  hasTouch,
}) => {
  test.skip(
    hasTouch,
    "F8 and F6 keyboard navigation applies to hardware keyboards",
  );
  const title = unique("Keyboard Findings");
  const documentId = await createDocument(
    page,
    title,
    [
      "The harbor felt very dark beneath the low pier.",
      "She never told the keeper where the brass key lay.",
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n",
  );

  await page.goto(`/documents/${documentId}`);
  const editor = page.getByRole("textbox", { name: title });
  await expect(editor).toBeVisible();

  const paragraphs = editor.locator("p");
  await moveCaretToEnd(paragraphs.nth(0), hasTouch);
  await page.keyboard.type(" ");
  await moveCaretToEnd(paragraphs.nth(1), hasTouch);
  await page.keyboard.type(" ");

  await expect(editor.locator(".writer-finding-underline")).toHaveCount(2, {
    timeout: 10_000,
  });

  // Press F8 -> moves to first finding (Weak prose), announces agent and note.
  await page.keyboard.press("F8");
  const announcer = page
    .locator('output[aria-live="polite"]')
    .filter({ hasText: /Weak prose:/ });
  await expect(announcer).toHaveCount(1);

  // Press F8 again -> moves to second finding (Open questions).
  await page.keyboard.press("F8");
  await expect(
    page
      .locator('output[aria-live="polite"]')
      .filter({ hasText: /Open questions:/ }),
  ).toHaveCount(1);

  // Shift+F8 returns to the first finding.
  await page.keyboard.press("Shift+F8");
  await expect(announcer).toHaveCount(1);

  // On docked viewports, F6 moves focus straight into that highlighted card's actions.
  if (assistantDocked(viewport)) {
    await page.keyboard.press("F6");
    await expect(
      assistantPane(page).getByRole("button", { name: "Discuss in Chat" }),
    ).toBeFocused();
  }

  // Open Findings tab and activate "Answer in Chat" on the Open questions card.
  await openFindingsTab(page, viewport, hasTouch);
  await assistantPane(page)
    .getByRole("button", { name: "Answer in Chat" })
    .click();

  await expect(
    assistantPane(page).getByRole("tab", { name: /^Chat/ }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(
    assistantPane(page).getByRole("region", {
      name: "Pinned Open questions finding",
    }),
  ).toBeVisible();
  const messageBox = assistantPane(page).getByRole("textbox", {
    name: "Message the assistant",
  });
  await expect(messageBox).toBeFocused();
  await expectAccessible(page);

  await messageBox.fill("She kept it hidden to protect her brother.");
  await messageBox.press("Enter");
  await expect(
    assistantPane(page)
      .getByRole("log", { name: "Conversation" })
      .getByText("What it read"),
  ).toBeVisible({ timeout: 10_000 });

  // Save draft and reload the page -> Answer in Chat resumes the SAME thread!
  await editor.click();
  await page.keyboard.press("ControlOrMeta+s");
  await expect(
    page.getByRole("banner").getByText("Saved", { exact: true }),
  ).toBeVisible({ timeout: 10_000 });

  await page.reload();
  await expect(editor).toBeVisible();
  await expect(editor.locator(".writer-finding-underline")).toHaveCount(2, {
    timeout: 10_000,
  });

  await openFindingsTab(page, viewport, hasTouch);
  await assistantPane(page)
    .getByRole("button", { name: "Answer in Chat" })
    .click();
  await expect(
    assistantPane(page)
      .getByRole("log", { name: "Conversation" })
      .getByText("She kept it hidden to protect her brother.", { exact: true }),
  ).toBeVisible({ timeout: 10_000 });
});

test("persists global Pause across reload with zero review requests while keeping Chat available", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const title = unique("Pause Draft");
  const documentId = await createDocument(
    page,
    title,
    [
      "The harbor felt very dark beneath the low pier.",
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n",
  );

  let reviewRequests = 0;
  page.on("request", (req) => {
    if (
      req.method() === "POST" &&
      req.url().includes(`/api/v1/documents/${documentId}/reviews`)
    ) {
      reviewRequests += 1;
    }
  });

  try {
    await page.goto(`/documents/${documentId}`);
    const editor = page.getByRole("textbox", { name: title });
    await expect(editor).toBeVisible();
    await openAssistant(page, viewport, hasTouch);

    // Click Pause -> status reads "Paused by you" and persists across reload!
    const pauseResponse = page.waitForResponse(
      (res) =>
        res.request().method() === "PUT" &&
        res.url().includes("/api/v1/pair-writer/pause") &&
        res.ok(),
    );
    await press(
      assistantPane(page).getByRole("button", { name: "Pause" }),
      hasTouch,
    );
    await pauseResponse;
    await expect(assistantPane(page).getByText("Paused by you")).toBeVisible();
    await expectAccessible(page);

    await page.reload();
    await expect(editor).toBeVisible();
    await openAssistant(page, viewport, hasTouch);
    await expect(assistantPane(page).getByText("Paused by you")).toBeVisible({
      timeout: 10_000,
    });

    // Type into the document and wait past the active pause window -> ZERO review requests leave.
    const pauseWindowMs = await activePauseWindowMs(page);
    if (!assistantDocked(viewport)) {
      await closeAssistant(page, viewport, hasTouch);
    }
    await moveCaretToEnd(editor.locator("p").first(), hasTouch);
    await page.keyboard.type(" Very quiet.");
    await page.waitForTimeout(pauseWindowMs + 350);
    expect(reviewRequests).toBe(0);

    // Chat still answers while background review is paused.
    await openAssistant(page, viewport, hasTouch);
    await press(
      assistantPane(page).getByRole("tab", { name: /^Chat/ }),
      hasTouch,
    );
    await press(
      assistantPane(page).getByRole("button", {
        name: "Give me some ideas about how I can improve this text",
      }),
      hasTouch,
    );
    await expect(
      assistantPane(page)
        .getByRole("log", { name: "Conversation" })
        .getByText("What it read"),
    ).toBeVisible({ timeout: 10_000 });
    expect(reviewRequests).toBe(0);

    // Resume background review -> waiting change is reviewed after quiet window.
    await press(
      assistantPane(page).getByRole("button", { name: "Resume" }),
      hasTouch,
    );
    await expect(editor.locator(".writer-finding-underline")).toHaveCount(1, {
      timeout: 10_000,
    });
    expect(reviewRequests).toBeGreaterThanOrEqual(1);
  } finally {
    await page.request
      .put("/api/v1/pair-writer/pause", {
        data: { paused: false, resumeAnyway: false },
      })
      .catch(() => {});
  }
});

test("stops background review requests while a Chat reply streams and resumes once it finishes", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const title = unique("Chat Priority Draft");
  const documentId = await createDocument(
    page,
    title,
    [
      "The harbor felt very dark beneath the low pier.",
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n",
  );

  let reviewRequests = 0;
  page.on("request", (req) => {
    if (
      req.method() === "POST" &&
      req.url().includes(`/api/v1/documents/${documentId}/reviews`)
    ) {
      reviewRequests += 1;
    }
  });

  const chatResolvers: Array<() => void> = [];
  await page.route("**/api/v1/threads/*/turns", async (route) => {
    if (route.request().method() !== "POST") {
      await route.continue();
      return;
    }
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    chatResolvers.push(release);
    const response = await route.fetch();
    await gate;
    await route.fulfill({ response }).catch(() => {});
  });

  await page.goto(`/documents/${documentId}`);
  const editor = page.getByRole("textbox", { name: title });
  await expect(editor).toBeVisible();

  await openAssistant(page, viewport, hasTouch);
  await press(
    assistantPane(page).getByRole("tab", { name: /^Chat/ }),
    hasTouch,
  );
  const box = assistantPane(page).getByRole("textbox", {
    name: "Message the assistant",
  });
  await box.fill("How is the pacing here?");
  await box.press("Enter");
  await expect(
    assistantPane(page).getByRole("button", { name: "Stop" }),
  ).toBeVisible();

  const pauseWindowMs = await activePauseWindowMs(page);
  if (!assistantDocked(viewport)) {
    await closeAssistant(page, viewport, hasTouch);
  }
  await moveCaretToEnd(editor.locator("p").first(), hasTouch);
  await page.keyboard.type(" Very cold wind.");
  await page.waitForTimeout(pauseWindowMs + 350);
  expect(reviewRequests).toBe(0);

  chatResolvers.shift()?.();
  await expect(editor.locator(".writer-finding-underline")).toHaveCount(1, {
    timeout: 10_000,
  });
  expect(reviewRequests).toBe(1);
});

test("runs a blind background-review A/B trial without overlapping underlines, tracks implicit outcomes, and adopts a review variant", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const canaryDoc = "SYNTHETIC-E2E-REVIEW-AB-CANARY-4e72";
  const title = unique("Review AB Draft");
  const documentId = await createDocument(
    page,
    title,
    [
      `The harbor felt very dark beneath the low pier near ${canaryDoc}.`,
      "She never told the keeper where the brass key lay.",
      CLEAN_FICTION_PADDING,
    ].join("\n\n") + "\n",
  );

  try {
    await page.goto(`/documents/${documentId}`);
    const editor = page.getByRole("textbox", { name: title });
    await expect(editor).toBeVisible();
    await openFindingsTab(page, viewport, hasTouch);

    // 1. Configure an opt-in Short-pause review prompt-only A/B trial (100%, 1 sample).
    await press(
      assistantPane(page).getByRole("button", { name: "Model settings" }),
      hasTouch,
    );
    const dialog = page.getByRole("dialog", { name: "Model settings" });
    await expect(dialog).toBeVisible();
    await press(dialog.getByRole("tab", { name: "A/B trials" }), hasTouch);

    const configSection = dialog.getByRole("region", {
      name: "Configure A/B trial",
    });
    await press(
      configSection.getByRole("button", { name: /Trial mode/i }),
      hasTouch,
    );
    await press(
      page.getByRole("option", { name: "Short-pause review" }),
      hasTouch,
    );
    await press(
      configSection.getByRole("button", { name: /Challenger prompt/i }),
      hasTouch,
    );
    await press(
      page.getByRole("option", { name: /pause-combined-strict@/i }),
      hasTouch,
    );
    await configSection
      .getByRole("textbox", { name: /Max samples/i })
      .fill("1");
    await press(
      configSection.getByRole("button", { name: "Start A/B trial" }),
      hasTouch,
    );

    const currentSection = dialog.getByRole("region", {
      name: "Current A/B trial",
    });
    await expect(currentSection).toContainText(
      "Active Short-pause review A/B trial",
    );
    await expectAccessible(page);
    await press(dialog.getByRole("button", { name: "Close" }), hasTouch);
    await expect(dialog).toBeHidden();

    // 2. Edit the two paragraphs and pause -> blind comparison appears in Findings with ZERO colliding underlines in the editor.
    if (!assistantDocked(viewport)) {
      await closeAssistant(page, viewport, hasTouch);
    }
    const paragraphs = editor.locator("p");
    await moveCaretToEnd(paragraphs.nth(0), hasTouch);
    await page.keyboard.type(" ");
    await moveCaretToEnd(paragraphs.nth(1), hasTouch);
    await page.keyboard.type(" ");

    await openFindingsTab(page, viewport, hasTouch);
    const compareRegion = assistantPane(page).getByRole("region", {
      name: "Blind review A/B comparison",
    });
    await expect(compareRegion).toBeVisible({ timeout: 12_000 });
    await expect(editor.locator(".writer-finding-underline")).toHaveCount(0);

    const blindText = await compareRegion.innerText();
    expect(blindText).not.toContain("scripted-pair-writer");
    expect(blindText).not.toContain("pause-combined-focused");
    expect(blindText).not.toContain("pause-combined-strict");
    await expectAccessible(page);

    // 3. Pick Option A -> activates ONLY Option A's findings and draws its underlines.
    await press(
      compareRegion.getByRole("button", { name: "Prefer A" }),
      hasTouch,
    );
    await expect(compareRegion).toBeHidden({ timeout: 10_000 });
    const underlines = editor.locator(".writer-finding-underline");
    await expect(underlines).toHaveCount(2, { timeout: 10_000 });

    // 4. Dismiss one finding and act on the other (edit its cited passage).
    const cards = assistantPane(page)
      .getByRole("list", { name: "Findings" })
      .locator(":scope > li");
    await expect(cards).toHaveCount(2);
    await press(
      cards.nth(1).getByRole("button", { name: "Dismiss" }),
      hasTouch,
    );
    await expect(cards).toHaveCount(1);

    if (!assistantDocked(viewport)) {
      await closeAssistant(page, viewport, hasTouch);
    }
    const remainingUnderline = editor
      .locator(".writer-finding-underline")
      .first();
    await editor.focus();
    await remainingUnderline.evaluate((node) => {
      const range = document.createRange();
      range.selectNodeContents(node);
      const sel = globalThis.getSelection();
      sel?.removeAllRanges();
      sel?.addRange(range);
    });
    await page.keyboard.type("pitch black");
    await expect(underlines).toHaveCount(0);

    // 5. Open Statistics tab -> verify background-review A/B stats + implicit finding outcomes, adopt a review variant, and verify zero-prose export.
    await openFindingsTab(page, viewport, hasTouch);
    await press(
      assistantPane(page).getByRole("button", { name: "Model settings" }),
      hasTouch,
    );
    await expect(dialog).toBeVisible();
    await press(dialog.getByRole("tab", { name: "Statistics" }), hasTouch);

    const implicitFindings = dialog.getByRole("region", {
      name: "Implicit finding outcomes",
    });
    await expect(implicitFindings).toBeVisible({ timeout: 10_000 });
    await expect(implicitFindings).toContainText("Short-pause review");
    await expectAccessible(page);

    const exportResp = await page.request.get(
      "/api/v1/pair-writer/ab-stats/export",
    );
    expect(exportResp.status()).toBe(200);
    const exportText = await exportResp.text();
    expect(exportText).toContain('"findingOutcomes"');
    expect(exportText).not.toContain(canaryDoc);
    expect(exportText).not.toContain("very dark");

    const adoptBtn = dialog
      .getByRole("region", { name: "Per-variant statistics" })
      .getByRole("row", { name: /pause-combined-strict@/i })
      .getByRole("button", { name: "Adopt" });
    await press(adoptBtn, hasTouch);
    await expect(dialog).toContainText(/Adopted .*pause-combined-strict/i);

    await press(dialog.getByRole("button", { name: "Close" }), hasTouch);
  } finally {
    await page.request.delete("/api/v1/pair-writer/ab-trial").catch(() => {});
    await page.request
      .put("/api/v1/pair-writer/models", {
        data: { pauseReview: "scripted-pair-writer" },
      })
      .catch(() => {});
    await page.request
      .put("/api/v1/pair-writer/prompts", {
        data: { pauseReview: "pause-combined-focused" },
      })
      .catch(() => {});
  }
});
