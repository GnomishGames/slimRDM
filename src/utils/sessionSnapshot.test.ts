import { describe, expect, test } from "vitest";
import type { Connection, PaneNode, Session } from "../types";
import {
  dropStale, parseSnapshot, REMOTE_CLOSE_DELAY_MS, restoreSnapshot, SAVE_DELAY_MS, saveDelay, takeSnapshot,
} from "./sessionSnapshot";

const conn = (id: string): Connection => ({
  id,
  label: id,
  host: "h",
  port: 22,
  username: "secret-user",
  connectionType: "ssh",
  authType: "password",
  tags: [],
  createdAt: 0,
});

const session = (id: string, connection: Connection, tabId = id): Session => ({
  id, connectionId: connection.id, connection, status: "connected", openedAt: 0, tabId,
});

const leaf = (sessionId: string): PaneNode => ({ type: "leaf", sessionId });

const [a, b, c] = ["a", "b", "c"].map(conn);
const split: PaneNode = { type: "split", direction: "vertical", ratio: 0.3, first: leaf("a1"), second: leaf("b1") };
const state = {
  sessions: [session("a1", a), session("c1", c), session("b1", b, "a1")],
  tabLayouts: { a1: split },
  activeSessionId: "b1",
};
const conversation = { id: "conv", cwd: "/x" };
const DAY = 24 * 60 * 60 * 1000;
const snapshot = (used: Record<string, number> = {}) => takeSnapshot(state, {
  lastUsedAt: new Map(Object.entries(used)),
  claude: new Map([["b1", conversation]]),
});
const roundTrip = () => parseSnapshot(JSON.stringify(snapshot()))!;

describe("restoreSnapshot", () => {
  test("round-trips tabs, splits, ids and the active pane", () => {
    const out = restoreSnapshot(roundTrip(), [a, b, c]);
    expect(out.sessions.map((s) => [s.id, s.connectionId, s.tabId])).toEqual([
      ["a1", "a", "a1"], ["b1", "b", "a1"], ["c1", "c", "c1"],
    ]);
    expect(out.tabLayouts).toEqual({ a1: split });
    expect(out.activeSessionId).toBe("b1");
    expect(out.sessions.map((s) => s.claude)).toEqual([undefined, conversation, undefined]);
    expect(out.sessions.every((s) => s.restored && s.status === "disconnected")).toBe(true);
  });

  test("uses the connection as it is now", () => {
    const edited = { ...a, host: "new-host" };
    expect(restoreSnapshot(roundTrip(), [edited]).sessions[0].connection.host).toBe("new-host");
  });

  test("collapses a split whose primary connection was deleted", () => {
    const out = restoreSnapshot(roundTrip(), [b, c]);
    expect(out.sessions.map((s) => [s.id, s.tabId])).toEqual([["b1", "b1"], ["c1", "c1"]]);
    expect(out.tabLayouts).toEqual({});
  });

  test("falls back to the first tab when the active pane is gone", () => {
    expect(restoreSnapshot(roundTrip(), [c]).activeSessionId).toBe("c1");
  });

  test("restores nothing when every connection was deleted", () => {
    expect(restoreSnapshot(roundTrip(), [])).toEqual({ sessions: [], tabLayouts: {}, activeSessionId: null });
  });
});

describe("dropStale", () => {
  const kept = (used: Record<string, number>) =>
    restoreSnapshot(dropStale(snapshot(used)), [a, b, c]).sessions.map((s) => s.id);

  test("drops sessions unused for over 3 days before the last activity", () => {
    expect(kept({ a1: 10 * DAY, b1: 7 * DAY, c1: 7 * DAY - 1 })).toEqual(["a1", "b1"]);
  });

  test("keeps the rest of a split", () => {
    expect(kept({ a1: 1 * DAY, b1: 10 * DAY, c1: 10 * DAY })).toEqual(["b1", "c1"]);
  });

  test("time away does not count", () => {
    expect(kept({ a1: 1, b1: 2, c1: 3 })).toEqual(["a1", "b1", "c1"]);
  });

  test("keeps everything in a snapshot from before use was recorded", () => {
    const { lastUsedAt: _, ...old } = snapshot();
    expect(dropStale(old).connectionIds).toEqual(old.connectionIds);
  });
});

test("the snapshot holds no connection details", () => {
  expect(JSON.stringify(snapshot())).not.toContain("secret-user");
});

test("parseSnapshot rejects missing, corrupt and unknown data", () => {
  for (const bad of [null, "", "{\"version\":1,", "null", "{}", "{\"version\":2,\"tabs\":[],\"connectionIds\":{}}"]) {
    expect(parseSnapshot(bad)).toBeNull();
  }
});

test("only a close caused by the remote delays saving", () => {
  const remote = new Set(["x"]);
  expect(saveDelay(["x", "y"], ["y"], remote)).toBe(REMOTE_CLOSE_DELAY_MS);
  expect(saveDelay(["x", "y"], ["x"], remote)).toBe(SAVE_DELAY_MS);
  expect(saveDelay(["x"], ["x", "z"], remote)).toBe(SAVE_DELAY_MS);
});
