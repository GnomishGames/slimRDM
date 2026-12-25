import type { Terminal } from "@xterm/xterm";

// xterm.js only lets a plain click-drag select text when the remote program
// hasn't enabled mouse tracking (vim, htop, Copilot's TUI, etc. all request
// it). Otherwise it forwards the raw mouse event to the pty instead of
// selecting — xterm's own escape hatch is holding Shift, which flips
// MouseEvent.shiftKey and makes SelectionService.shouldForceSelection() true.
//
// We want drag-select to always win, so on mousedown we swallow the real
// event before it reaches xterm's listeners and re-dispatch a clone with
// shiftKey forced true. The clone re-enters this same capture listener, but
// since its shiftKey is already true it passes straight through untouched.
//
// Only while mouse tracking is on: without it xterm reads Shift as "extend the
// existing selection", so a forced one makes plain drags select nothing.
//
// Trade-off: the remote program stops receiving mouse input while this is
// active — no clicking inside remote TUIs, no mouse-scroll in less/htop.
export function attachForceSelection(container: HTMLElement, term: Terminal): () => void {
  const onMouseDown = (ev: MouseEvent) => {
    if (ev.shiftKey || ev.button !== 0 || term.modes.mouseTrackingMode === "none") return;
    ev.stopImmediatePropagation();
    ev.preventDefault();
    ev.target?.dispatchEvent(new MouseEvent(ev.type, {
      bubbles: true,
      cancelable: true,
      view: window,
      detail: ev.detail,
      screenX: ev.screenX,
      screenY: ev.screenY,
      clientX: ev.clientX,
      clientY: ev.clientY,
      ctrlKey: ev.ctrlKey,
      altKey: ev.altKey,
      shiftKey: true,
      metaKey: ev.metaKey,
      button: ev.button,
      buttons: ev.buttons,
      relatedTarget: ev.relatedTarget,
    }));
  };

  container.addEventListener("mousedown", onMouseDown, { capture: true });
  return () => container.removeEventListener("mousedown", onMouseDown, { capture: true });
}
