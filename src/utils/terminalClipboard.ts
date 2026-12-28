import type { Terminal } from "@xterm/xterm";
import { clipboard } from "./tauri";
import { useSettingsStore } from "../store/settingsStore";
import { useToastStore } from "../store/toastStore";

const CTRL_V = "\x16";

export function copyText(text: string) {
  const { show } = useToastStore.getState();
  clipboard.setSystem(text)
    .then(() => show("Copied"))
    .catch((err) => show(`Copy failed: ${err}`, 4000));
}

/**
 * The text a program asks to copy with OSC 52 ("c;<base64>"), or null. A "?"
 * asks to read the clipboard instead, which a remote host must never be able to
 * do; it isn't valid base64, so it ends up here as null too.
 */
export function osc52Text(data: string): string | null {
  try {
    const bytes = atob(data.slice(data.indexOf(";") + 1));
    return new TextDecoder().decode(Uint8Array.from(bytes, (c) => c.charCodeAt(0))) || null;
  } catch {
    return null;
  }
}

/**
 * Copy and paste for an opened terminal, whatever is running in it. The
 * copy-on-select setting only adds to this; the keys work without it.
 *
 * Left alone, xterm turns Ctrl+C and Ctrl+V into ^C and ^V and drops OSC 52,
 * which is how programs copy for themselves, over SSH in particular.
 *
 * `psReadLine`: the shell is PowerShell on Windows, which pastes on ^V by itself.
 */
export function attachClipboard(term: Terminal, { psReadLine = false } = {}): () => void {
  // Kept from when the text was selected: a full-screen program can redraw
  // different text under the highlight before it is copied.
  let selected = "";
  const onSelect = () => {
    selected = term.getSelection();
    if (selected && useSettingsStore.getState().behavior.copyOnSelect) copyText(selected);
  };
  term.onSelectionChange(onSelect);

  // xterm reports no change when a cleared selection is made again over exactly
  // the same cells. This runs after its own mouseup handler, on the document.
  const onMouseUp = () => { if (!selected && term.hasSelection()) onSelect(); };
  window.addEventListener("mouseup", onMouseUp);

  // macOS copies and pastes with Cmd, which the webview handles.
  const isMac = navigator.userAgent.includes("Mac");
  let ctrlV = false;
  term.attachCustomKeyEventHandler((ev) => {
    const ctrl = ev.type === "keydown" && ev.ctrlKey && !ev.altKey && !ev.metaKey && !isMac;
    // keyCode, like xterm, so that non-Latin layouts work.
    ctrlV = ctrl && !ev.shiftKey && ev.keyCode === 86;
    if (ctrlV) return false; // the webview pastes, unless xterm cancels the key
    if (ctrl && ev.keyCode === 67 && (selected || ev.shiftKey)) {
      ev.preventDefault();
      if (selected) copyText(selected);
      term.clearSelection(); // so that the next Ctrl+C interrupts
      return false;
    }
    return true;
  });

  term.element?.addEventListener("paste", (ev) => {
    if (!ctrlV) return;
    const text = ev.clipboardData?.getData("text/plain");
    // Without bracketed paste, PowerShell would run each line as it arrives;
    // PSReadLine's own paste doesn't.
    const runsLines = psReadLine && !term.modes.bracketedPasteMode && /[\r\n]/.test(text ?? "");
    if (text && !runsLines) return;
    // No text can still be an image, which some programs fetch themselves on ^V.
    ev.preventDefault();
    ev.stopPropagation();
    term.input(CTRL_V);
  }, { capture: true });

  term.parser.registerOscHandler(52, (data) => {
    const text = osc52Text(data);
    if (text) copyText(text);
    return true;
  });

  return () => window.removeEventListener("mouseup", onMouseUp);
}
