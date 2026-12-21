import type { Locator, Page, ViewportSize } from "@playwright/test";
import { expect, expectAccessible, test } from "./fixtures";
import { writeDocumentFile } from "./outside.js";

// ADR 0007's navigator breakpoint, 60 rem, in CSS pixels at the 16 px root.
function docked(viewport: ViewportSize | null): boolean {
  return (viewport?.width ?? 0) >= 960;
}

// Each worker runs an isolated service; unique titles also keep failures clear.
function unique(label: string): string {
  return `${label} ${crypto.randomUUID().slice(0, 8)}`;
}

// Taps on touch screens and clicks elsewhere, as a writer would.
async function press(locator: Locator, hasTouch: boolean) {
  if (hasTouch) await locator.tap();
  else await locator.click();
}

function isContent(value: unknown): value is { markdown: string } {
  return (
    typeof value === "object" &&
    value !== null &&
    "markdown" in value &&
    typeof value.markdown === "string"
  );
}

function isWorkspace(
  value: unknown,
): value is { items: { id: string; title: string }[] } {
  return (
    typeof value === "object" &&
    value !== null &&
    "items" in value &&
    Array.isArray(value.items)
  );
}

// Creates a document through the service, at the top level or in a folder.
async function createDocument(
  page: Page,
  title: string,
  markdown = "",
  parentId: string | null = null,
): Promise<string> {
  const documentId = crypto.randomUUID();
  const response = await page.request.post("/api/v1/documents", {
    data: { documentId, parentId, beforeId: null, title, markdown },
  });
  expect(response.status()).toBe(201);
  return documentId;
}

async function createFolder(page: Page, title: string): Promise<string> {
  const folderId = crypto.randomUUID();
  const response = await page.request.post("/api/v1/folders", {
    data: { folderId, parentId: null, beforeId: null, title },
  });
  expect(response.status()).toBe(201);
  return folderId;
}

async function type(page: Page, text: string) {
  await page.keyboard.type(text);
}

// Moves the caret with a key the browser handles, then waits a frame for it
// to report the new selection, as it does long before a writer's next key.
async function moveCaret(page: Page, key: string) {
  await page.keyboard.press(key);
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => resolve(null))),
  );
}

async function storedContent(page: Page, documentId: string): Promise<string> {
  const response = await page.request.get(
    `/api/v1/documents/${documentId}/content`,
  );
  expect(response.status()).toBe(200);
  const body: unknown = await response.json();
  if (!isContent(body)) throw new Error("content response has no markdown");
  return body.markdown;
}

async function workspaceItems(page: Page) {
  const response = await page.request.get("/api/v1/workspace");
  const body: unknown = await response.json();
  if (!isWorkspace(body)) throw new Error("workspace response has no items");
  return body.items;
}

// The unsaved text this page keeps for a document in IndexedDB, as
// ADR 0007's browser storage section describes, or null when there is none.
async function unsavedText(
  page: Page,
  documentId: string,
): Promise<string | null> {
  return page.evaluate(
    (id) =>
      new Promise<string | null>((resolve, reject) => {
        const open = indexedDB.open("writer");
        open.onerror = () => reject(new Error("cannot open IndexedDB"));
        open.onsuccess = () => {
          const records = open.result
            .transaction("unsavedText")
            .objectStore("unsavedText")
            .getAll();
          records.onerror = () => reject(new Error("cannot read records"));
          records.onsuccess = () => {
            const list: unknown[] = Array.isArray(records.result)
              ? records.result
              : [];
            const record = list.find(
              (item) =>
                typeof item === "object" &&
                item !== null &&
                "documentId" in item &&
                item.documentId === id,
            );
            resolve(
              record &&
                typeof record === "object" &&
                "markdown" in record &&
                typeof record.markdown === "string"
                ? record.markdown
                : null,
            );
          };
        };
      }),
    documentId,
  );
}

function surface(page: Page, title: string): Locator {
  return page.getByRole("textbox", { name: title, exact: true });
}

async function openDocument(page: Page, documentId: string, title: string) {
  await page.goto(`/documents/${documentId}`);
  const editor = surface(page, title);
  await expect(editor).toBeVisible();
  return editor;
}

function saveStatus(page: Page, label: string): Locator {
  return page.getByRole("banner").getByText(label, { exact: true });
}

function isContentPath(url: URL): boolean {
  return /^\/api\/v1\/documents\/[^/]+\/content$/.test(url.pathname);
}

// Where the header's title text starts, where the document's text starts,
// the boxes the title must not overlap, and each docked pane's width and
// distance from the page, in CSS pixels.
async function headerLayout(page: Page) {
  return page.evaluate(() => {
    const textLeft = (element: Element | null) => {
      if (!element) throw new Error("element missing");
      const range = document.createRange();
      range.selectNodeContents(element);
      return range.getBoundingClientRect().left;
    };
    const box = (element: Element | null) => {
      if (!element) throw new Error("element missing");
      const { left, right } = element.getBoundingClientRect();
      return { left, right };
    };
    const banner = document.querySelector("header");
    const buttons = [...(banner?.querySelectorAll("button") ?? [])];
    const named = (name: string) =>
      buttons.find((button) => {
        const label = button.getAttribute("aria-label");
        return name === "Assistant"
          ? Boolean(label?.startsWith("Assistant"))
          : label === name;
      }) ?? null;
    const main = document.querySelector("main");
    let sheet = document.querySelector("[role=textbox]");
    while (sheet && sheet.parentElement !== main) sheet = sheet.parentElement;
    const sheetBox = box(sheet);
    const pane = (id: string) => {
      const element = document.getElementById(id);
      if (!element || element.hidden) return null;
      const { left, right, width } = element.getBoundingClientRect();
      return {
        width,
        gap: Math.max(sheetBox.left - right, left - sheetBox.right),
      };
    };
    return {
      navigatorPane: pane("navigator-pane"),
      assistantPane: pane("assistant-pane"),
      title: textLeft(document.querySelector("h1 button")),
      text: textLeft(document.querySelector("[role=textbox] p")),
      heading: box(document.querySelector("h1")),
      status: box(banner?.querySelector("[data-state]") ?? null),
      logo: box(banner?.querySelector("img") ?? null),
      navigator: box(named("Navigator")),
      assistant: box(named("Assistant")),
    };
  });
}

// ADR 0007's maximum docked pane widths, 24 and 32 rem, in CSS pixels.
const paneMaxWidths = { navigatorPane: 384, assistantPane: 512 } as const;

test("starts the title over the document's text, with docked panes meeting the page, in each pane layout", async ({
  page,
  viewport,
  hasTouch,
  browserName,
}) => {
  const title = unique(
    "Harbor at the end of a very long day of rain, wind, and gulls over the quay",
  );
  const documentId = await createDocument(
    page,
    title,
    "Gulls wheeled over the harbor at dawn.\n",
  );
  const editor = await openDocument(page, documentId, title);
  await expect(saveStatus(page, "Saved")).toBeVisible();
  await expect(
    page.getByRole("banner").getByRole("button", { name: title }),
  ).toBeVisible();
  // WebKit skips painting edited or traversed paragraphs under
  // content-visibility: auto; Chromium keeps it for long-manuscript layout.
  const blockVisibility = await editor
    .locator(":scope > p")
    .first()
    .evaluate((element) => getComputedStyle(element).contentVisibility);
  expect(blockVisibility).toBe(browserName === "webkit" ? "visible" : "auto");

  const expectLayout = async () => {
    const layout = await headerLayout(page);
    expect(layout.logo.right).toBeLessThan(layout.navigator.left);
    // Where the text starts under the navigator's button, the title starts
    // after it instead.
    if (layout.text >= layout.navigator.right + 16) {
      expect(Math.abs(layout.title - layout.text)).toBeLessThanOrEqual(1);
    } else {
      expect(layout.title).toBeGreaterThan(layout.navigator.right);
    }
    expect(layout.heading.left).toBeGreaterThanOrEqual(layout.navigator.right);
    expect(layout.heading.right).toBeLessThanOrEqual(layout.status.left);
    expect(layout.status.right).toBeLessThanOrEqual(layout.assistant.left);
    // A docked pane takes the room beside the page, up to its maximum; only
    // a scroll bar's gutter may separate them.
    for (const name of ["navigatorPane", "assistantPane"] as const) {
      const pane = layout[name];
      if (pane && pane.width < paneMaxWidths[name] - 1) {
        expect(pane.gap).toBeLessThanOrEqual(20);
      }
    }
  };

  await expectLayout();
  const width = viewport?.width ?? 0;
  for (const [name, docksFrom] of [
    ["Navigator", 960],
    ["Assistant", 1200],
  ] as const) {
    if (width < docksFrom) continue;
    await press(
      name === "Assistant"
        ? page.getByRole("banner").getByRole("button", { name: /^Assistant/ })
        : page.getByRole("banner").getByRole("button", { name, exact: true }),
      hasTouch,
    );
    await expect(
      page.getByRole(name === "Navigator" ? "navigation" : "complementary", {
        name,
      }),
    ).toBeHidden();
    await expectLayout();
  }
  await expectAccessible(page);
});

test("saves typed text without an explicit save and keeps it after a reload", async ({
  page,
  hasTouch,
}) => {
  const title = unique("Harbor");
  const documentId = await createDocument(page, title);
  const editor = await openDocument(page, documentId, title);
  await expect(saveStatus(page, "Saved")).toBeVisible();

  await press(editor, hasTouch);
  await type(page, "Gulls wheeled over the harbor at dawn.");
  await expect
    .poll(() => storedContent(page, documentId), {
      intervals: [100, 100, 100],
    })
    .toBe("Gulls wheeled over the harbor at dawn.\n");
  await expect(saveStatus(page, "Saved")).toBeVisible();
  await expectAccessible(page);

  await page.reload();
  await expect(surface(page, title)).toHaveText(
    "Gulls wheeled over the harbor at dawn.",
  );
});

test("saves at once on Mod+S and formats from the keyboard", async ({
  page,
  hasTouch,
}) => {
  const title = unique("Quay");
  const documentId = await createDocument(page, title);
  const editor = await openDocument(page, documentId, title);
  await press(editor, hasTouch);
  await type(page, "## Lanterns");
  await page.keyboard.press("Enter");
  await type(page, "Ropes creaked ");
  await page.keyboard.press("ControlOrMeta+b");
  await type(page, "loudly");
  await page.keyboard.press("ControlOrMeta+b");
  await type(page, ".");

  // The idle delay is a second, so a save this soon came from the shortcut.
  const saved = page.waitForRequest(
    (request) =>
      request.method() === "PUT" && request.url().endsWith("/content"),
    { timeout: 800 },
  );
  await page.keyboard.press("ControlOrMeta+s");
  await saved;
  await expect
    .poll(() => storedContent(page, documentId))
    .toBe("## Lanterns\n\nRopes creaked **loudly**.\n");
});

test("creates, edits, and removes a link from the keyboard", async ({
  page,
  hasTouch,
}) => {
  const title = unique("Chart");
  const documentId = await createDocument(page, title);
  const editor = await openDocument(page, documentId, title);
  await press(editor, hasTouch);
  await type(page, "See the chart");
  for (let index = 0; index < "chart".length; index++) {
    await page.keyboard.press("Shift+ArrowLeft");
  }

  await page.keyboard.press("ControlOrMeta+k");
  const dialog = page.getByRole("dialog", { name: "Add link" });
  await expect(dialog).toBeVisible();
  const address = dialog.getByRole("textbox", { name: "Address" });
  await expect(address).toBeFocused();
  await expectAccessible(page);
  await address.fill("javascript:alert(1)");
  await address.press("Enter");
  await expect(
    dialog.getByText("Use a web, mail, or phone address."),
  ).toBeVisible();
  await address.fill("https://example.com/chart");
  await address.press("Enter");
  await expect(dialog).toBeHidden();
  await expect(editor).toBeFocused();
  await expect(editor.getByRole("link", { name: "chart" })).toHaveAttribute(
    "href",
    "https://example.com/chart",
  );
  await moveCaret(page, "ControlOrMeta+End");
  await type(page, ".");
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe("See the [chart](https://example.com/chart).\n");

  // Back past the period, then inside the link's closing marker.
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ControlOrMeta+k");
  const edit = page.getByRole("dialog", { name: "Edit link" });
  await expect(edit.getByRole("textbox", { name: "Address" })).toHaveValue(
    "https://example.com/chart",
  );
  await edit
    .getByRole("textbox", { name: "Address" })
    .fill("https://example.com/map");
  await edit.getByRole("textbox", { name: "Address" }).press("Enter");
  await expect(edit).toBeHidden();
  await expect(editor).toBeFocused();
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe("See the [chart](https://example.com/map).\n");

  await page.keyboard.press("ControlOrMeta+k");
  await page
    .getByRole("dialog", { name: "Edit link" })
    .getByRole("button", { name: "Remove link" })
    .click();
  await expect(editor.getByRole("link")).toHaveCount(0);
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe("See the chart.\n");
});

// The distance between the tops of the first two lines of a paragraph, and
// the paragraph's line height, in CSS pixels.
async function lineSpacing(paragraph: Locator) {
  return paragraph.evaluate((element) => {
    const texts = [...element.childNodes].filter(
      (node) => node.nodeType === Node.TEXT_NODE,
    );
    const top = (node: ChildNode | undefined) => {
      if (!node) throw new Error("line missing");
      const range = document.createRange();
      range.selectNodeContents(node);
      return range.getBoundingClientRect().top;
    };
    return {
      gap: top(texts[1]) - top(texts[0]),
      lineHeight: Number.parseFloat(getComputedStyle(element).lineHeight),
    };
  });
}

test("puts lines directly under each other on Enter, and starts a paragraph on Enter twice", async ({
  page,
  hasTouch,
}) => {
  const title = unique("Dialogue");
  const documentId = await createDocument(page, title);
  const editor = await openDocument(page, documentId, title);
  await press(editor, hasTouch);
  await type(page, "¿Vienes mañana?");
  await page.keyboard.press("Enter");
  await type(page, "Are you coming tomorrow?");
  const spacing = await lineSpacing(editor.locator("p").first());
  expect(Math.abs(spacing.gap - spacing.lineHeight)).toBeLessThanOrEqual(1);

  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await type(page, "Mañana no.");
  await expect(editor.locator("p")).toHaveCount(2);
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe("¿Vienes mañana?\\\nAre you coming tomorrow?\n\nMañana no.\n");
});

test("ends formatting at its closing marker and at line breaks, showing the markers at the caret", async ({
  page,
  hasTouch,
}) => {
  const title = unique("Shore");
  const documentId = await createDocument(
    page,
    title,
    "See the [chart](https://example.com/chart)\n",
  );
  const editor = await openDocument(page, documentId, title);
  const markers = editor.locator("[data-marker]");
  await press(editor, hasTouch);
  await moveCaret(page, "ControlOrMeta+End");
  await expect(markers).toHaveText(["[", "](https://example.com/chart)"]);
  await type(page, "!");
  await page.keyboard.press("Enter");
  await type(page, "The *tide*");
  await expect(markers).toHaveText(["*", "*"]);
  await expectAccessible(page);
  await type(page, " rose");
  await expect(markers).toHaveCount(0);
  await page.keyboard.press("Enter");
  await type(page, "Gulls **cried**");
  await page.keyboard.press("Enter");
  await type(page, "Foam `hissed`");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await type(page, "Calm.");
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe(
      "See the [chart](https://example.com/chart)!\\\nThe *tide* rose\\\nGulls **cried**\\\nFoam `hissed`\n\nCalm.\n",
    );
});

test("steps across a marker one stop at a time, and removes formatting by deleting its marker", async ({
  page,
  hasTouch,
}) => {
  const title = unique("Current");
  const markdown = "Plain *soft* text.\n";
  const documentId = await createDocument(page, title, markdown);
  const editor = await openDocument(page, documentId, title);
  const markers = editor.locator("[data-marker]");
  await press(editor, hasTouch);
  await moveCaret(page, "ControlOrMeta+Home");
  await expect(markers).toHaveCount(0);
  for (let index = 0; index < "Plain ".length; index++) {
    await moveCaret(page, "ArrowRight");
  }
  await expect(markers).toHaveText(["*", "*"]);
  await moveCaret(page, "ControlOrMeta+End");
  await expect(markers).toHaveCount(0);
  await page.keyboard.press("ControlOrMeta+s");
  expect(await storedContent(page, documentId)).toBe(markdown);

  // From the end, back to the run's closing marker: outside it, then inside.
  for (let index = 0; index < " text.".length; index++) {
    await moveCaret(page, "ArrowLeft");
  }
  await moveCaret(page, "ArrowLeft");
  await type(page, "er");
  await moveCaret(page, "ArrowRight");
  await type(page, ",");
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe("Plain *softer*, text.\n");

  await moveCaret(page, "ArrowLeft");
  await page.keyboard.press("Backspace");
  await expect(markers).toHaveCount(0);
  await expect(editor.locator("em")).toHaveCount(0);
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe("Plain softer, text.\n");
  await page.keyboard.press("ControlOrMeta+z");
  await page.keyboard.press("ControlOrMeta+s");
  await expect
    .poll(() => storedContent(page, documentId), { intervals: [50, 100, 150] })
    .toBe("Plain *softer*, text.\n");
});

test("renames the document from the header, and the navigator follows", async ({
  page,
  viewport,
  hasTouch,
}) => {
  const title = unique("Lighthouse");
  const renamed = unique("Lantern room");
  const documentId = await createDocument(page, title);
  await openDocument(page, documentId, title);

  await press(
    page.getByRole("banner").getByRole("button", { name: title }),
    hasTouch,
  );
  const field = page.getByRole("textbox", { name: "Document title" });
  await expect(field).toBeFocused();
  await expect(field).toHaveValue(title);
  await expectAccessible(page);
  await field.fill(`  ${renamed}  `);
  await field.press("Enter");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(renamed);
  await expect(surface(page, renamed)).toBeVisible();

  const navigator = page.getByRole("navigation", { name: "Navigator" });
  if (!docked(viewport)) {
    await press(
      page.getByRole("banner").getByRole("button", {
        name: "Navigator",
        exact: true,
      }),
      hasTouch,
    );
  }
  await expect(
    navigator.getByRole("row", { name: renamed, exact: true }),
  ).toBeVisible();

  // Escape leaves the title as it was.
  if (!docked(viewport)) await page.keyboard.press("Escape");
  await press(
    page.getByRole("banner").getByRole("button", { name: renamed }),
    hasTouch,
  );
  await field.fill("Discarded");
  await field.press("Escape");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(renamed);

  await page.reload();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(renamed);
});

// Over the 64 KiB a page may send as it unloads, so a reload leaves the text
// to the unsaved-text record rather than a last save.
const longOpening = `${Array.from(
  { length: 900 },
  (_, index) =>
    `Wave ${index} broke against the stone wall and ran back into the gray water.`,
).join("\n\n")}\n`;

test("keeps text through an unreachable service and a reload, then saves it", async ({
  page,
  hasTouch,
}) => {
  expect(new TextEncoder().encode(longOpening).length).toBeGreaterThan(
    64 * 1024,
  );
  const title = unique("Breakwater");
  const documentId = await createDocument(page, title, longOpening);
  const editor = await openDocument(page, documentId, title);

  // Saves fail as if the service had stopped; reading still works.
  await page.route(isContentPath, (route) =>
    route.request().method() === "PUT"
      ? route.abort("connectionrefused")
      : route.fallback(),
  );
  await press(editor, hasTouch);
  await moveCaret(page, "ControlOrMeta+End");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await type(page, "Fog rolled over the breakwater.");
  await expect(saveStatus(page, "Retrying…")).toBeVisible();
  await expectAccessible(page);
  // Too long to send as the page unloads, the text lives on in the
  // unsaved-text record.
  await expect
    .poll(() => unsavedText(page, documentId))
    .toBe(`${longOpening}\nFog rolled over the breakwater.\n`);
  expect(await storedContent(page, documentId)).toBe(longOpening);

  await page.reload();
  await expect(surface(page, title)).toContainText(
    "Fog rolled over the breakwater.",
  );
  await expect(saveStatus(page, "Retrying…")).toBeVisible();

  await page.unroute(isContentPath);
  await expect(saveStatus(page, "Saved")).toBeVisible({ timeout: 20_000 });
  expect(await storedContent(page, documentId)).toBe(
    `${longOpening}\nFog rolled over the breakwater.\n`,
  );
});

test("keeps both versions when the file changes outside Writer", async ({
  page,
  hasTouch,
  servicePort,
}) => {
  // A folder of its own, so no other test's item lands beside the copy.
  const title = unique("Tide");
  const folderId = await createFolder(page, unique("Tides"));
  const documentId = await createDocument(
    page,
    title,
    "The tide came in slowly.\n",
    folderId,
  );
  const editor = await openDocument(page, documentId, title);

  // Holds the recovery's read of the stored content, so the conflict status
  // stays long enough to check.
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  const content = (url: URL) =>
    url.pathname === `/api/v1/documents/${documentId}/content`;
  await page.route(content, async (route) => {
    if (route.request().method() === "GET") await held;
    await route.fallback();
  });

  writeDocumentFile(
    servicePort,
    documentId,
    "The tide went out in another editor.\n",
  );
  await press(editor, hasTouch);
  await moveCaret(page, "ControlOrMeta+End");
  await type(page, " Writer adds this.");
  await page.keyboard.press("ControlOrMeta+s");
  await expect(saveStatus(page, "Conflict")).toBeVisible();
  await expectAccessible(page);

  release();
  await expect(saveStatus(page, "Saved")).toBeVisible();
  const copyTitle = `${title} (saved elsewhere)`;
  const notice = page.getByText(`kept that version as “${copyTitle}”`, {
    exact: false,
  });
  await expect(notice).toBeVisible();
  await expect(editor).toHaveText("The tide came in slowly. Writer adds this.");
  expect(await storedContent(page, documentId)).toBe(
    "The tide came in slowly. Writer adds this.\n",
  );

  const items = await workspaceItems(page);
  const index = items.findIndex((item) => item.id === documentId);
  const copy = items[index + 1];
  expect(copy?.title).toBe(copyTitle);
  expect(await storedContent(page, copy?.id ?? "")).toBe(
    "The tide went out in another editor.\n",
  );

  await page.getByRole("main").getByRole("button", { name: "Dismiss" }).click();
  await expect(notice).toBeHidden();
});

test("sets a document's language with the keyboard and keeps it across reload, rename, and move", async ({
  page,
  hasTouch,
}) => {
  const folderTitle = unique("Relatos");
  const title = unique("Bahía");
  const renamed = unique("¿Dónde está el faro?");
  const spanish =
    "¿Dónde quedó la lámpara? ¡Qué silencio sobre la bahía húmeda!\n";
  const folderId = await createFolder(page, folderTitle);
  const documentId = await createDocument(page, title, spanish);
  const editor = await openDocument(page, documentId, title);

  const heading = page.getByRole("heading", { level: 1 });
  const picker = page
    .getByRole("banner")
    .getByRole("button", { name: /Document language/i });
  await expect(editor).toHaveAttribute("lang", "en");
  await expect(heading).toHaveAttribute("lang", "en");
  await expect(picker).toContainText("English");
  if (hasTouch) {
    const box = await picker.boundingBox();
    expect(box?.height).toBeGreaterThanOrEqual(44);
    expect(box?.width).toBeGreaterThanOrEqual(44);
  }

  // Operate the language picker with the keyboard alone.
  await picker.focus();
  await expect(picker).toBeFocused();
  await page.keyboard.press("Enter");
  const listbox = page.getByRole("listbox");
  await expect(listbox).toBeVisible();
  await expect(listbox.getByRole("option", { name: "English" })).toBeVisible();
  await expect(listbox.getByRole("option", { name: "Español" })).toBeVisible();
  await expectAccessible(page);

  const updated = page.waitForResponse(
    (response) =>
      response.request().method() === "PUT" &&
      response.url().endsWith(`/api/v1/documents/${documentId}/language`),
  );
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  expect((await updated).status()).toBe(200);

  await expect(picker).toContainText("Español");
  await expect(editor).toHaveAttribute("lang", "es");
  await expect(heading).toHaveAttribute("lang", "es");
  expect(await storedContent(page, documentId)).toBe(spanish);
  await expectAccessible(page);

  // Survives a reload.
  await page.reload();
  const reloadedEditor = surface(page, title);
  await expect(reloadedEditor).toHaveAttribute("lang", "es");
  await expect(heading).toHaveAttribute("lang", "es");
  await expect(picker).toContainText("Español");

  // Survives a rename, and the title input carries lang="es".
  await press(heading.getByRole("button", { name: title }), hasTouch);
  const titleInput = page.getByRole("textbox", { name: "Document title" });
  await expect(titleInput).toHaveAttribute("lang", "es");
  const renameSaved = page.waitForResponse(
    (response) =>
      response.request().method() === "PUT" &&
      response.url().endsWith(`/api/v1/documents/${documentId}/title`),
  );
  await titleInput.fill(renamed);
  await titleInput.press("Enter");
  expect((await renameSaved).status()).toBe(200);
  await expect(surface(page, renamed)).toHaveAttribute("lang", "es");
  await expect(picker).toContainText("Español");

  // Survives a move into a folder.
  const moved = await page.request.put(
    `/api/v1/documents/${documentId}/position`,
    { data: { parentId: folderId, beforeId: null } },
  );
  expect(moved.status()).toBe(200);
  await page.reload();
  await expect(surface(page, renamed)).toHaveAttribute("lang", "es");
  await expect(heading).toHaveAttribute("lang", "es");
  await expect(picker).toContainText("Español");
  expect(await storedContent(page, documentId)).toBe(spanish);
});
