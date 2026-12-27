import type { Terminal } from "@xterm/xterm";

/** The private modes that turn mouse tracking on. */
const TRACKING_MODES = [9, 1000, 1002, 1003];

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
// xterm also drops the selection on every mouse report it sends. A program that
// tracks all motion (Claude Code, Codex, OpenCode) would lose it to the first
// movement after the drag, before it could be copied, so plain movement and
// right-clicks (for the context menu's Copy) are held back while text is selected.
//
// Setting a mouse mode drops it as well, even one that is already on. Claude Code
// repeats its modes when input arrives after a pause, and that includes the click
// that starts a drag, so the repeats are skipped until the selection is gone.
//
// Trade-off: the remote program stops receiving mouse input while this is
// active — no clicking inside remote TUIs, no mouse-scroll in less/htop.
export function attachForceSelection(container: HTMLElement, term: Terminal): () => void {
  let dragging = false;
  const isTracking = () => term.modes.mouseTrackingMode !== "none";
  const keepsSelection = () => isTracking() && (dragging || term.hasSelection());

  const onMouseMove = (ev: MouseEvent) => {
    if (!ev.buttons && keepsSelection()) ev.stopPropagation();
  };

  const onMouseDown = (ev: MouseEvent) => {
    if (ev.button === 2 && keepsSelection()) ev.stopPropagation();
    if (ev.button !== 0 || !isTracking()) return;
    dragging = true;
    if (ev.shiftKey) return;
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

  const onMouseUp = () => { dragging = false; };

  term.parser.registerCsiHandler({ prefix: "?", final: "h" }, (params) =>
    keepsSelection() && params.every((mode) => TRACKING_MODES.includes(mode as number)));

  container.addEventListener("mousedown", onMouseDown, { capture: true });
  window.addEventListener("mouseup", onMouseUp, { capture: true });
  container.addEventListener("mousemove", onMouseMove, { capture: true });
  return () => {
    container.removeEventListener("mousedown", onMouseDown, { capture: true });
    window.removeEventListener("mouseup", onMouseUp, { capture: true });
    container.removeEventListener("mousemove", onMouseMove, { capture: true });
  };
}
