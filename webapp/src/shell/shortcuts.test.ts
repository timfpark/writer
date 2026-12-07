import { describe, expect, it } from "vitest";
import { nextRegion } from "./regions";
import {
  ariaKeys,
  findingStep,
  historyKeys,
  isHistoryShortcut,
  isPauseShortcut,
  isWebKit,
  keyLabel,
  navigatorShortcut,
  pauseKeys,
} from "./shortcuts";

function key(init: KeyboardEventInit): KeyboardEvent {
  return new KeyboardEvent("keydown", init);
}

describe("shortcuts", () => {
  it.each([
    [{ key: "F2" }, "rename"],
    [{ key: "Delete" }, "delete"],
    [{ key: "Backspace", metaKey: true }, "delete"],
    [{ key: "Backspace", ctrlKey: true }, "delete"],
    [{ key: "F10", shiftKey: true }, "menu"],
    [{ key: "ContextMenu" }, "menu"],
    [{ key: "ArrowUp", altKey: true }, "moveUp"],
    [{ key: "ArrowDown", altKey: true }, "moveDown"],
    [{ key: "Backspace" }, null],
    [{ key: "F2", shiftKey: true }, null],
    [{ key: "ArrowDown" }, null],
    [{ key: "ArrowDown", altKey: true, shiftKey: true }, null],
  ])("reads %o in the navigator as %s", (init, expected) => {
    expect(navigatorShortcut(key(init))).toBe(expected);
  });

  it.each([
    [["Mod", "Shift", "\\"], "⇧⌘\\", "Ctrl+Shift+\\"],
    [["Alt", "ArrowUp"], "⌥↑", "Alt+↑"],
    [["Mod", "Backspace"], "⌘⌫", "Ctrl+Backspace"],
    [["Shift", "F10"], "⇧F10", "Shift+F10"],
  ])(
    "labels %o as %s on Apple platforms and %s elsewhere",
    (keys, apple, other) => {
      expect(keyLabel(keys, true)).toBe(apple);
      expect(keyLabel(keys, false)).toBe(other);
    },
  );

  it("lists both modifiers Mod stands for in aria-keyshortcuts", () => {
    expect(ariaKeys(["Mod", "Shift", "\\"])).toBe(
      "Control+Shift+\\ Meta+Shift+\\",
    );
    expect(ariaKeys(pauseKeys)).toBe("Control+Shift+P Meta+Shift+P");
    expect(ariaKeys(historyKeys)).toBe("Control+Shift+H Meta+Shift+H");
    expect(ariaKeys(["Shift", "F10"])).toBe("Shift+F10");
  });

  it("matches Mod+Shift+H for history", () => {
    expect(
      isHistoryShortcut(key({ code: "KeyH", metaKey: true, shiftKey: true })),
    ).toBe(true);
    expect(
      isHistoryShortcut(key({ code: "KeyH", ctrlKey: true, shiftKey: true })),
    ).toBe(true);
    expect(isHistoryShortcut(key({ code: "KeyH", metaKey: true }))).toBe(false);
    expect(
      isHistoryShortcut(
        key({ code: "KeyH", metaKey: true, shiftKey: true, repeat: true }),
      ),
    ).toBe(false);
  });

  it("matches Mod+Shift+P for pause and F8 / Shift+F8 for finding stepping", () => {
    expect(
      isPauseShortcut(key({ code: "KeyP", metaKey: true, shiftKey: true })),
    ).toBe(true);
    expect(
      isPauseShortcut(key({ code: "KeyP", ctrlKey: true, shiftKey: true })),
    ).toBe(true);
    expect(isPauseShortcut(key({ code: "KeyP", metaKey: true }))).toBe(false);
    expect(
      isPauseShortcut(
        key({ code: "KeyP", metaKey: true, shiftKey: true, repeat: true }),
      ),
    ).toBe(false);

    expect(findingStep(key({ key: "F8" }))).toBe(1);
    expect(findingStep(key({ key: "F8", shiftKey: true }))).toBe(-1);
    expect(findingStep(key({ key: "F8", ctrlKey: true }))).toBe(null);
    expect(findingStep(key({ key: "F8", altKey: true }))).toBe(null);
  });
});

describe("regions", () => {
  const all = ["navigator", "writing", "assistant"] as const;

  it("steps through the shown regions in order and wraps around", () => {
    expect(nextRegion("navigator", 1, [...all])).toBe("writing");
    expect(nextRegion("assistant", 1, [...all])).toBe("navigator");
    expect(nextRegion("navigator", -1, [...all])).toBe("assistant");
    expect(nextRegion("writing", 1, ["writing", "assistant"])).toBe(
      "assistant",
    );
    expect(nextRegion("writing", 1, ["writing"])).toBe("writing");
  });

  it("starts at the first or last region from outside them all", () => {
    expect(nextRegion(null, 1, [...all])).toBe("navigator");
    expect(nextRegion(null, -1, [...all])).toBe("assistant");
    expect(nextRegion("navigator", 1, ["writing"])).toBe("writing");
  });
});

describe("isWebKit", () => {
  it.each([
    [
      "iPadOS Safari (desktop mode)",
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3 Safari/605.1.15",
      true,
    ],
    [
      "iPadOS Chrome (WebKit)",
      "Mozilla/5.0 (iPad; CPU OS 18_3 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/134.0.0.0 Mobile/15E148 Safari/604.1",
      true,
    ],
    [
      "iOS Firefox (WebKit)",
      "Mozilla/5.0 (iPhone; CPU iPhone OS 18_3 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/134.0 Mobile/15E148 Safari/605.1.15",
      true,
    ],
    [
      "Desktop Chrome",
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36",
      false,
    ],
    [
      "Headless Chrome",
      "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/135.0.0.0 Safari/537.36",
      false,
    ],
    [
      "Android Chrome",
      "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Mobile Safari/537.36",
      false,
    ],
    [
      "Desktop Firefox",
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:136.0) Gecko/20100101 Firefox/136.0",
      false,
    ],
  ])("identifies %s as WebKit=%s", (_label, userAgent, expected) => {
    expect(isWebKit(userAgent)).toBe(expected);
  });
});
