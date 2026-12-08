import type { Locator, Page } from "@playwright/test";
import { expect, expectAccessible, test, trackCreated } from "./fixtures";

function unique(label: string): string {
  return `${label} ${crypto.randomUUID().slice(0, 8)}`;
}

async function press(locator: Locator, hasTouch: boolean) {
  if (hasTouch) await locator.tap();
  else await locator.click();
}

async function createDocument(
  page: Page,
  title: string,
  markdown = "",
): Promise<string> {
  const id = crypto.randomUUID();
  const response = await page.request.post("/api/v1/documents", {
    data: {
      documentId: id,
      parentId: null,
      beforeId: null,
      title,
      markdown,
    },
  });
  expect(response.status()).toBe(201);
  trackCreated(page, "document", id);
  return id;
}

async function openDocument(
  page: Page,
  documentId: string,
  title: string,
): Promise<Locator> {
  await page.goto(`/documents/${documentId}`);
  await expect(
    page.getByRole("banner").getByRole("button", { name: title }),
  ).toBeVisible();
  const editor = page.getByRole("textbox", { name: title });
  await expect(editor).toBeVisible();
  return editor;
}

function parseWordCount(text: string): number {
  const match = /([\d,]+)\s+words?/i.exec(text);
  if (!match?.[1]) throw new Error(`could not parse word count from '${text}'`);
  return Number(match[1].replace(/,/g, ""));
}

function parseSecondsFromExactLabel(label: string): number {
  // Parse only the duration before the "(includes up to 15 seconds..." note.
  const head = label.split("(includes")[0] ?? label;
  const h = /(\d+)\s+hours?/i.exec(head);
  const m = /(\d+)\s+minutes?/i.exec(head);
  const s = /(\d+)\s+seconds?/i.exec(head);
  return (
    Number(h?.[1] ?? 0) * 3600 + Number(m?.[1] ?? 0) * 60 + Number(s?.[1] ?? 0)
  );
}

async function localDateOnPage(page: Page): Promise<string> {
  return page.evaluate(() => {
    const d = new Date();
    const pad = (n: number) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
  });
}

async function getDailyTotals(
  page: Page,
  date: string,
): Promise<{ wordsWritten: number; activeWritingSeconds: number }> {
  const res = await page.request.get(`/api/v1/activity/daily?date=${date}`);
  expect(res.status()).toBe(200);
  const raw: unknown = await res.json();
  const wordsWritten =
    typeof raw === "object" &&
    raw !== null &&
    "wordsWritten" in raw &&
    typeof raw.wordsWritten === "number"
      ? raw.wordsWritten
      : -1;
  const activeWritingSeconds =
    typeof raw === "object" &&
    raw !== null &&
    "activeWritingSeconds" in raw &&
    typeof raw.activeWritingSeconds === "number"
      ? raw.activeWritingSeconds
      : -1;
  return { wordsWritten, activeWritingSeconds };
}

test("hides measures when no document is open and renders readable, non-overlapping measures when open", async ({
  page,
}) => {
  await page.goto("/");
  await expect(page.getByText("No document is open")).toBeVisible();
  await expect(page.locator("[data-writing-measures]")).toHaveCount(0);

  const title = unique("Harbor Dawn Measures");
  const markdown = [
    "---",
    "title: Frontmatter Ignored",
    "---",
    "",
    "# Harbor",
    "",
    "*Quiet* **lanterns** glowed along [the quay](https://example.com).",
    "",
  ].join("\n");
  const documentId = await createDocument(page, title, markdown);
  await openDocument(page, documentId, title);

  const docMeasure = page.locator('[data-measure="document"]');
  const todayMeasure = page.locator('[data-measure="today"]');
  await expect(docMeasure).toBeVisible();
  await expect(todayMeasure).toBeVisible();
  // Frontmatter and Markdown syntax are stripped: 7 prose words.
  await expect(docMeasure).toContainText("Document: 7 words / 0m");

  const docLabel = (await docMeasure.getAttribute("title")) ?? "";
  const todayLabel = (await todayMeasure.getAttribute("title")) ?? "";
  expect(docLabel).toContain("7 words");
  expect(docLabel).toContain("15 seconds");
  expect(todayLabel).toContain("excludes pasted");
  expect(todayLabel).toContain("15 seconds");

  // Verify the measures row never overlaps the header's outer controls or title.
  const overlap = await page.evaluate(() => {
    const intersects = (a: DOMRect, b: DOMRect) =>
      a.left < b.right - 1 &&
      a.right > b.left + 1 &&
      a.top < b.bottom - 1 &&
      a.bottom > b.top + 1;
    const banner = document.querySelector("header");
    const measures = banner?.querySelector("[data-writing-measures]");
    const heading = banner?.querySelector("h1");
    if (!banner || !measures || !heading) return "missing";
    const mBox = measures.getBoundingClientRect();
    const hBox = heading.getBoundingClientRect();
    if (intersects(mBox, hBox)) return "overlaps heading";
    for (const button of banner.querySelectorAll("button")) {
      if (measures.contains(button) || heading.contains(button)) continue;
      if (intersects(mBox, button.getBoundingClientRect())) {
        return `overlaps button ${button.getAttribute("aria-label") ?? button.textContent}`;
      }
    }
    return null;
  });
  expect(overlap).toBeNull();

  await expectAccessible(page);
});

test("tracks typing vs paste, replacements, deletions, document switching, blur pausing, and reload persistence", async ({
  page,
  hasTouch,
}) => {
  const titleA = unique("Activity Doc A");
  const titleB = unique("Activity Doc B");
  const docA = await createDocument(page, titleA, "");
  const docB = await createDocument(page, titleB, "Two words.\n");

  const editorA = await openDocument(page, docA, titleA);
  const docMeasure = page.locator('[data-measure="document"]');
  const todayMeasure = page.locator('[data-measure="today"]');
  await expect(docMeasure).toContainText("Document: 0 words / 0m");

  const todayDate = await localDateOnPage(page);
  const baseline = await getDailyTotals(page, todayDate);

  // Type "hello" one character at a time -> counts once (1 word, not 5).
  await press(editorA, hasTouch);
  await page.keyboard.type("hello");
  await expect(docMeasure).toContainText("Document: 1 word /");
  await expect
    .poll(async () => parseWordCount((await todayMeasure.textContent()) ?? ""))
    .toBe(baseline.wordsWritten + 1);

  // Replace "hello" with "goodbye" -> counts one additional word (+2 total).
  // Select with Shift+ArrowLeft rather than ControlOrMeta+a: under Linux iPad
  // emulation, Tiptap's macKeymap binds Ctrl-a to selectTextblockStart while
  // prosemirror-keymap still sees a Linux navigator.platform.
  for (let i = 0; i < "hello".length; i += 1) {
    await page.keyboard.press("Shift+ArrowLeft");
  }
  await page.keyboard.type("goodbye");
  await expect(editorA).toHaveText("goodbye");
  await expect(docMeasure).toContainText("Document: 1 word /");
  await expect
    .poll(async () => parseWordCount((await todayMeasure.textContent()) ?? ""))
    .toBe(baseline.wordsWritten + 2);

  // Paste 4 words -> increases document words to 5, earns 0 daily word credit.
  await editorA.evaluate((el) => {
    const dt = new DataTransfer();
    dt.setData("text/plain", " one two three four");
    const event = new ClipboardEvent("paste", {
      clipboardData: dt,
      bubbles: true,
      cancelable: true,
    });
    el.dispatchEvent(event);
  });
  await expect(docMeasure).toContainText("Document: 5 words /");
  expect(parseWordCount((await todayMeasure.textContent()) ?? "")).toBe(
    baseline.wordsWritten + 2,
  );

  // Typing after paste credits only the newly typed word ("five").
  await page.keyboard.type(" five");
  await expect(docMeasure).toContainText("Document: 6 words /");
  await expect
    .poll(async () => parseWordCount((await todayMeasure.textContent()) ?? ""))
    .toBe(baseline.wordsWritten + 3);

  // Deleting "five" reduces document words to 5 but preserves gross today words (+3).
  for (let i = 0; i < 5; i += 1) {
    await page.keyboard.press("Backspace");
  }
  await expect(docMeasure).toContainText("Document: 5 words /");
  expect(parseWordCount((await todayMeasure.textContent()) ?? "")).toBe(
    baseline.wordsWritten + 3,
  );

  // Wait for active writing time to tick up (>= 1s), then blur to pause immediately.
  await expect
    .poll(
      async () =>
        parseSecondsFromExactLabel(
          (await docMeasure.getAttribute("title")) ?? "",
        ),
      { timeout: 5_000, intervals: [100, 100, 100] },
    )
    .toBeGreaterThanOrEqual(1);

  await page.evaluate(() => window.dispatchEvent(new Event("blur")));
  const pausedSeconds = parseSecondsFromExactLabel(
    (await docMeasure.getAttribute("title")) ?? "",
  );
  await page.waitForTimeout(1_500);
  const afterBlurSeconds = parseSecondsFromExactLabel(
    (await docMeasure.getAttribute("title")) ?? "",
  );
  expect(afterBlurSeconds).toBe(pausedSeconds);

  // Switch to Doc B: Doc B starts at 2 words / 0m while Today keeps workspace credit.
  const editorB = await openDocument(page, docB, titleB);
  await expect(docMeasure).toContainText("Document: 2 words / 0m");
  await expect
    .poll(async () => parseWordCount((await todayMeasure.textContent()) ?? ""))
    .toBe(baseline.wordsWritten + 3);

  // Type one word in Doc B, wait >= 1s, then reload and verify durable persistence.
  await press(editorB, hasTouch);
  await page.keyboard.press("End");
  await page.keyboard.type(" three");
  await expect(docMeasure).toContainText("Document: 3 words /");
  await expect
    .poll(async () => parseWordCount((await todayMeasure.textContent()) ?? ""))
    .toBe(baseline.wordsWritten + 4);
  await expect
    .poll(
      async () =>
        parseSecondsFromExactLabel(
          (await docMeasure.getAttribute("title")) ?? "",
        ),
      { timeout: 5_000, intervals: [100, 100, 100] },
    )
    .toBeGreaterThanOrEqual(1);

  // Blur to trigger an immediate flush before reload and wait for the service to record it.
  await page.evaluate(() => window.dispatchEvent(new Event("blur")));
  await expect
    .poll(async () => (await getDailyTotals(page, todayDate)).wordsWritten, {
      timeout: 5_000,
    })
    .toBe(baseline.wordsWritten + 4);

  await page.reload();
  await expect(
    page.getByRole("banner").getByRole("button", { name: titleB }),
  ).toBeVisible();
  await expect(docMeasure).toContainText("Document: 3 words /");
  await expect
    .poll(
      async () =>
        parseSecondsFromExactLabel(
          (await docMeasure.getAttribute("title")) ?? "",
        ),
      { timeout: 5_000 },
    )
    .toBeGreaterThanOrEqual(1);
  await expect
    .poll(async () => parseWordCount((await todayMeasure.textContent()) ?? ""))
    .toBe(baseline.wordsWritten + 4);

  // Switching back to Doc A confirms its lifetime active time persisted separately.
  await openDocument(page, docA, titleA);
  await expect
    .poll(
      async () =>
        parseSecondsFromExactLabel(
          (await docMeasure.getAttribute("title")) ?? "",
        ),
      { timeout: 5_000 },
    )
    .toBeGreaterThanOrEqual(pausedSeconds);

  await expectAccessible(page);
});

test("stops crediting active time at the 15-second idle cutoff without backfilling later edits", async ({
  page,
  hasTouch,
}) => {
  await page.clock.install();

  const title = unique("Idle Cutoff Doc");
  // Seed one initial word so waiting for "Document: 1 word / 0m" confirms the
  // lazy activity plugin has attached before user typing begins.
  const documentId = await createDocument(page, title, "Seed.\n");
  const editor = await openDocument(page, documentId, title);
  const docMeasure = page.locator('[data-measure="document"]');
  const todayMeasure = page.locator('[data-measure="today"]');
  await expect(docMeasure).toContainText("Document: 1 word / 0m");

  await press(editor, hasTouch);
  await page.keyboard.press("End");
  await page.keyboard.type(" start");
  await expect(docMeasure).toContainText("Document: 2 words /");
  await expect
    .poll(async () => parseWordCount((await todayMeasure.textContent()) ?? ""))
    .toBeGreaterThanOrEqual(1);

  // Advance 16 seconds with no further edits: think-time allowance caps at 15 s.
  await page.clock.fastForward(16_000);
  await expect
    .poll(async () =>
      parseSecondsFromExactLabel(
        (await docMeasure.getAttribute("title")) ?? "",
      ),
    )
    .toBe(15);

  // Advance another 10 idle seconds: active time must stay at 15 s.
  await page.clock.fastForward(10_000);
  expect(
    parseSecondsFromExactLabel((await docMeasure.getAttribute("title")) ?? ""),
  ).toBe(15);

  // Typing again after the idle gap must not backfill the intervening idle time.
  await page.keyboard.type(" again");
  await expect(docMeasure).toContainText("Document: 3 words /");
  expect(
    parseSecondsFromExactLabel((await docMeasure.getAttribute("title")) ?? ""),
  ).toBe(15);

  await expectAccessible(page);
});
