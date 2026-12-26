import { describe, expect, it, vi } from "vitest";
import type { ILink, ILinkProvider, Terminal } from "@xterm/xterm";
import { findPaths, registerPathLinks } from "./pathLinks";
import { clipboard } from "./tauri";

vi.mock("./tauri", () => ({ clipboard: { setSystem: vi.fn(async () => {}) } }));

const paths = (text: string) => findPaths(text).map((f) => f.path);

describe("findPaths", () => {
  it.each([
    ["  C:\\Users\\me\\pw.txt", "C:\\Users\\me\\pw.txt"],
    ["open C:/apps/x/main.rs:12:5 now", "C:/apps/x/main.rs"],
    ["see (/etc/ssh/sshd_config).", "/etc/ssh/sshd_config"],
    ["in ~/.ssh/config, then", "~/.ssh/config"],
    ["on \\\\nas\\share\\a.txt", "\\\\nas\\share\\a.txt"],
    ['run "C:\\Program Files\\App\\app.exe" -h', "C:\\Program Files\\App\\app.exe"],
  ])("finds the path in %s", (text, path) => {
    expect(paths(text)).toEqual([path]);
    expect(text.slice(findPaths(text)[0].index)).toMatch(new RegExp(`^${path.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&")}`));
  });

  it.each(["https://example.com/a/b", "and/or", "run /ship today", "12/25/2026", "a: b", "/ / /"])(
    "ignores %s", (text) => expect(paths(text)).toEqual([]));
});

describe("registerPathLinks", () => {
  const terminal = (rows: { text: string; isWrapped: boolean }[]) => {
    let provider: ILinkProvider | undefined;
    const getLine = (y: number) => rows[y] && {
      isWrapped: rows[y].isWrapped,
      length: rows[y].text.length,
      getCell: (x: number) => ({ getWidth: () => 1, getChars: () => rows[y].text[x].trim() }),
    };
    registerPathLinks({
      buffer: { active: { getLine } },
      registerLinkProvider: (p: ILinkProvider) => { provider = p; },
    } as unknown as Terminal);
    return (y: number) => {
      let links: ILink[] = [];
      provider!.provideLinks(y, (l) => { links = l ?? []; });
      return links;
    };
  };

  it("copies a path that wraps, from either row", () => {
    const linksAt = terminal([
      { text: "at C:\\one\\t", isWrapped: false },
      { text: "wo.txt end", isWrapped: true },
      { text: "no path   ", isWrapped: false },
    ]);
    for (const y of [1, 2]) {
      const [link] = linksAt(y);
      expect(link.range).toEqual({ start: { x: 4, y: 1 }, end: { x: 6, y: 2 } });
      link.activate({} as MouseEvent, link.text);
      expect(clipboard.setSystem).toHaveBeenLastCalledWith("C:\\one\\two.txt");
    }
    expect(linksAt(3)).toEqual([]);
  });
});
