import { afterEach, expect, test, vi } from "vitest";
import type { Terminal } from "@xterm/xterm";
import { attachForceSelection } from "./forceSelectionMouse";

afterEach(() => vi.unstubAllGlobals());

/** Press the left button in a terminal; returns the re-dispatched event, if any. */
function press(mouseTrackingMode: Terminal["modes"]["mouseTrackingMode"], shiftKey = false) {
  vi.stubGlobal("window", {});
  vi.stubGlobal("MouseEvent", class {
    constructor(public type: string, init: MouseEventInit) { Object.assign(this, init); }
  });
  let onMouseDown!: (ev: MouseEvent) => void;
  const container = {
    addEventListener: (_type: string, fn: typeof onMouseDown) => { onMouseDown = fn; },
  } as unknown as HTMLElement;
  attachForceSelection(container, { modes: { mouseTrackingMode } } as Terminal);

  const dispatchEvent = vi.fn();
  const stopImmediatePropagation = vi.fn();
  onMouseDown({
    type: "mousedown", button: 0, detail: 1, shiftKey,
    target: { dispatchEvent }, stopImmediatePropagation, preventDefault: vi.fn(),
  } as unknown as MouseEvent);
  expect(stopImmediatePropagation).toHaveBeenCalledTimes(dispatchEvent.mock.calls.length);
  return dispatchEvent.mock.calls[0]?.[0] as MouseEvent | undefined;
}

test("forces a selection while the remote program tracks the mouse", () => {
  expect(press("vt200")).toMatchObject({ type: "mousedown", detail: 1, shiftKey: true });
  expect(press("any")?.shiftKey).toBe(true);
});

test("leaves the press alone without mouse tracking, where Shift extends a selection", () => {
  expect(press("none")).toBeUndefined();
});

test("does not re-dispatch its own event", () => {
  expect(press("vt200", true)).toBeUndefined();
});
