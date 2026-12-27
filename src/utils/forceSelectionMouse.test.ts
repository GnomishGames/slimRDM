import { afterEach, expect, test, vi } from "vitest";
import type { Terminal } from "@xterm/xterm";
import { attachForceSelection } from "./forceSelectionMouse";

type TrackingMode = Terminal["modes"]["mouseTrackingMode"];

afterEach(() => vi.unstubAllGlobals());

function setup(mouseTrackingMode: TrackingMode, selected = false) {
  const on: Record<string, (ev: MouseEvent) => void> = {};
  const addEventListener = (type: string, fn: (ev: MouseEvent) => void) => { on[type] = fn; };
  let onSetMode!: (params: number[]) => boolean;
  vi.stubGlobal("window", { addEventListener });
  vi.stubGlobal("MouseEvent", class {
    constructor(public type: string, init: MouseEventInit) { Object.assign(this, init); }
  });
  attachForceSelection({ addEventListener } as unknown as HTMLElement, {
    modes: { mouseTrackingMode },
    hasSelection: () => selected,
    parser: { registerCsiHandler: (_id: unknown, fn: typeof onSetMode) => { onSetMode = fn; } },
  } as unknown as Terminal);

  return {
    /** True when the mode change is kept from xterm. */
    setMode: (...params: number[]) => onSetMode(params),
    /** Fires a mouse event; says whether xterm sees it, and what was dispatched instead. */
    fire(type: string, init: Partial<MouseEvent> = {}) {
      const dispatchEvent = vi.fn();
      const stop = vi.fn();
      on[type]({
        type, button: 0, buttons: 0, detail: 1, shiftKey: false, target: { dispatchEvent },
        stopPropagation: stop, stopImmediatePropagation: stop, preventDefault: vi.fn(), ...init,
      } as unknown as MouseEvent);
      return {
        reachesXterm: stop.mock.calls.length === 0,
        redispatched: dispatchEvent.mock.calls[0]?.[0] as MouseEvent | undefined,
      };
    },
  };
}

test("forces a selection while the remote program tracks the mouse", () => {
  const press = setup("vt200").fire("mousedown");
  expect(press.reachesXterm).toBe(false);
  expect(press.redispatched).toMatchObject({ type: "mousedown", detail: 1, shiftKey: true });
  expect(setup("any").fire("mousedown").redispatched?.shiftKey).toBe(true);
});

test("leaves the press alone without mouse tracking, where Shift extends a selection", () => {
  expect(setup("none").fire("mousedown")).toEqual({ reachesXterm: true, redispatched: undefined });
});

test("does not re-dispatch its own event", () => {
  expect(setup("vt200").fire("mousedown", { shiftKey: true }))
    .toEqual({ reachesXterm: true, redispatched: undefined });
});

test("holds back movement and right-clicks that would drop the selection", () => {
  const selected = setup("any", true);
  expect(selected.fire("mousemove").reachesXterm).toBe(false);
  expect(selected.fire("mousedown", { button: 2 }).reachesXterm).toBe(false);
  expect(selected.fire("mousemove", { buttons: 1 }).reachesXterm).toBe(true);
});

test("lets movement and right-clicks through when nothing is selected or tracked", () => {
  for (const term of [setup("any"), setup("none", true)]) {
    expect(term.fire("mousemove").reachesXterm).toBe(true);
    expect(term.fire("mousedown", { button: 2 }).reachesXterm).toBe(true);
  }
});

test("skips repeated mouse modes during a drag and while text is selected", () => {
  const dragging = setup("any");
  expect(dragging.setMode(1003)).toBe(false);
  dragging.fire("mousedown");
  expect(dragging.setMode(1000)).toBe(true);
  expect(dragging.setMode(1003)).toBe(true);
  dragging.fire("mouseup");
  expect(dragging.setMode(1003)).toBe(false);

  expect(setup("any", true).setMode(1002)).toBe(true);
});

test("applies other modes, and mouse tracking that was off, even with a selection", () => {
  expect(setup("any", true).setMode(2004)).toBe(false);
  expect(setup("any", true).setMode(1006)).toBe(false);
  expect(setup("none", true).setMode(1003)).toBe(false);
});
