import type { IBufferCell, IBuffer, ILink, Terminal } from "@xterm/xterm";
import { clipboard } from "./tauri";
import { useToastStore } from "../store/toastStore";

// WebLinksAddon only accepts what `new URL()` round-trips, which rules out file
// paths, so they get a link provider of their own.
//
// A path starts a word: C:\dir, C:/dir, \\server\share, ~/dir or /dir/file. A
// lone /word is left out because it is usually a command. Spaces only count
// inside quotes, and a colon ends the path so file.rs:12 yields the file.
const QUOTED = /(["'`])((?:[A-Za-z]:[\\/]|\\\\|~\/|\/)[^"'`<>|]+)\1/g;
const BARE = /(?<![^\s("'`[<])(?:[A-Za-z]:[\\/]|\\\\[^\s\\/]+\\|~\/|\/[^\s/:"'`<>|]+\/)[^\s:"'`<>|]*/g;

export function findPaths(text: string): { index: number; path: string }[] {
  const found = [...text.matchAll(QUOTED)].map((m) => ({ index: m.index + 1, path: m[2] }));
  for (const m of text.matchAll(BARE)) {
    if (found.some((f) => m.index >= f.index && m.index < f.index + f.path.length)) continue;
    found.push({ index: m.index, path: m[0].replace(/[.,;!?)\]}]+$/, "") });
  }
  return found;
}

/** The text of the wrapped line that row `y` is part of, and the cell of each character. */
function readLine(buffer: IBuffer, y: number) {
  let first = y;
  while (first > 0 && buffer.getLine(first)?.isWrapped) first--;
  let text = "";
  const cells: { x: number; y: number }[] = [];
  let cell: IBufferCell | undefined;
  for (let row = first; row === first || buffer.getLine(row)?.isWrapped; row++) {
    const line = buffer.getLine(row);
    if (!line) break;
    for (let x = 0; x < line.length; x++) {
      cell = line.getCell(x, cell);
      if (!cell?.getWidth()) continue; // second half of a wide character
      const chars = cell.getChars() || " ";
      text += chars;
      for (let i = 0; i < chars.length; i++) cells.push({ x: x + 1, y: row + 1 });
    }
  }
  return { text, cells };
}

/** Makes file paths in the terminal copy themselves when clicked. */
export function registerPathLinks(term: Terminal) {
  term.registerLinkProvider({
    provideLinks(y, callback) {
      const { text, cells } = readLine(term.buffer.active, y - 1);
      const links = findPaths(text).map(({ index, path }): ILink => ({
        text: path,
        range: { start: cells[index], end: cells[index + path.length - 1] },
        activate: () => {
          clipboard.setSystem(path)
            .then(() => useToastStore.getState().show("Copied"))
            .catch(() => {});
        },
      }));
      callback(links.filter((l) => l.range.start.y <= y && l.range.end.y >= y));
    },
  });
}
