import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Terminal } from "@xterm/xterm";
import { attachClipboard, osc52Text } from "./terminalClipboard";
import { clipboard } from "./tauri";

const behavior = { copyOnSelect: false };
vi.mock("./tauri", () => ({ clipboard: { setSystem: vi.fn(async () => {}) } }));
vi.mock("../store/settingsStore", () => ({ useSettingsStore: { getState: () => ({ behavior }) } }));

beforeEach(() => { behavior.copyOnSelect = false; });
afterEach(() => { vi.unstubAllGlobals(); vi.clearAllMocks(); });

/** A terminal with its clipboard attached, and ways to use it. */
function setup({ psReadLine = false, bracketedPasteMode = true, userAgent = "Windows" } = {}) {
  let selection = "";
  let onSelectionChange!: () => void;
  let onKey!: (ev: KeyboardEvent) => boolean;
  let onPaste!: (ev: ClipboardEvent) => void;
  let onMouseUp!: () => void;
  let onOsc52!: (data: string) => boolean;
  vi.stubGlobal("navigator", { userAgent });
  vi.stubGlobal("window", {
    addEventListener: (_type: string, fn: () => void) => { onMouseUp = fn; },
    removeEventListener: vi.fn(),
  });
  const input = vi.fn();
  attachClipboard({
    modes: { bracketedPasteMode },
    input,
    getSelection: () => selection,
    hasSelection: () => selection !== "",
    clearSelection: () => { selection = ""; onSelectionChange(); },
    onSelectionChange: (fn: typeof onSelectionChange) => { onSelectionChange = fn; },
    attachCustomKeyEventHandler: (fn: typeof onKey) => { onKey = fn; },
    element: { addEventListener: (_type: string, fn: typeof onPaste) => { onPaste = fn; } },
    parser: { registerOscHandler: (_id: number, fn: typeof onOsc52) => { onOsc52 = fn; } },
  } as unknown as Terminal, { psReadLine });

  return {
    input,
    osc52: (data: string) => onOsc52(data),
    redraw: (text: string) => { selection = text; },
    /** `reported`: whether xterm announces the selection, which it skips for a repeat. */
    select(text: string, reported = true) {
      selection = text;
      if (reported) onSelectionChange();
      onMouseUp();
    },
    /** True when xterm goes on to send the key to the program. */
    press: (key: string, mods: Partial<KeyboardEvent> = {}) => onKey({
      type: "keydown", ctrlKey: true, keyCode: key.charCodeAt(0), preventDefault: vi.fn(), ...mods,
    } as unknown as KeyboardEvent),
    /** True when xterm goes on to paste the text itself. */
    paste(text: string) {
      const stopPropagation = vi.fn();
      onPaste({
        clipboardData: { getData: () => text }, preventDefault: vi.fn(), stopPropagation,
      } as unknown as ClipboardEvent);
      return stopPropagation.mock.calls.length === 0;
    },
  };
}

test("Ctrl+C copies a selection with copy-on-select off, then interrupts again", () => {
  const term = setup();
  term.select("text");
  expect(clipboard.setSystem).not.toHaveBeenCalled();
  expect(term.press("C")).toBe(false);
  expect(clipboard.setSystem).toHaveBeenCalledExactlyOnceWith("text");
  expect(term.press("C")).toBe(true);
  expect(clipboard.setSystem).toHaveBeenCalledTimes(1);
});

test("Ctrl+Shift+C copies and never reaches the program", () => {
  const term = setup();
  expect(term.press("C", { shiftKey: true })).toBe(false);
  expect(clipboard.setSystem).not.toHaveBeenCalled();
  term.select("text");
  expect(term.press("C", { shiftKey: true })).toBe(false);
  expect(clipboard.setSystem).toHaveBeenCalledExactlyOnceWith("text");
});

test("copies what was selected, not what was drawn over it since", () => {
  const term = setup();
  term.select("before");
  term.redraw("after");
  term.press("C");
  expect(clipboard.setSystem).toHaveBeenCalledExactlyOnceWith("before");
});

test("copies the same cells again although xterm reports no change", () => {
  const term = setup();
  term.select("text");
  term.press("C");
  term.select("text", false);
  term.press("C");
  expect(clipboard.setSystem).toHaveBeenCalledTimes(2);
});

test("copy-on-select copies once for each selection", () => {
  behavior.copyOnSelect = true;
  const term = setup();
  term.select("text");
  expect(clipboard.setSystem).toHaveBeenCalledExactlyOnceWith("text");
});

test("Ctrl+V is left to the webview, which pastes the text", () => {
  const term = setup();
  expect(term.press("V")).toBe(false);
  expect(term.paste("one\ntwo")).toBe(true);
  expect(term.input).not.toHaveBeenCalled();
});

test("Ctrl+V reaches the program as ^V when the clipboard has no text", () => {
  const term = setup();
  term.press("V");
  expect(term.paste("")).toBe(false);
  expect(term.input).toHaveBeenCalledExactlyOnceWith("\x16");
});

test("PowerShell pastes several lines itself, so that they don't run", () => {
  const term = setup({ psReadLine: true, bracketedPasteMode: false });
  term.press("V");
  expect(term.paste("one\r\ntwo")).toBe(false);
  expect(term.input).toHaveBeenCalledExactlyOnceWith("\x16");
  expect(term.paste("one")).toBe(true);

  const claude = setup({ psReadLine: true, bracketedPasteMode: true });
  claude.press("V");
  expect(claude.paste("one\r\ntwo")).toBe(true);
});

test("macOS keeps Ctrl+C and Ctrl+V for the program", () => {
  const term = setup({ userAgent: "Macintosh; Intel Mac OS X" });
  term.select("text");
  expect(term.press("C")).toBe(true);
  expect(term.press("V")).toBe(true);
});

test("programs can copy with OSC 52 but not read the clipboard", () => {
  const term = setup();
  expect(term.osc52("c;aMOpbGxvIOKckw==")).toBe(true);
  expect(clipboard.setSystem).toHaveBeenCalledExactlyOnceWith("héllo ✓");
  expect(term.osc52("c;?")).toBe(true);
  expect(term.input).not.toHaveBeenCalled();
  expect(clipboard.setSystem).toHaveBeenCalledTimes(1);
  expect(osc52Text("c;")).toBeNull();
  expect(osc52Text(";dG11eA==")).toBe("tmux");
});
