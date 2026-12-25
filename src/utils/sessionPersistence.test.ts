import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ClaudeConversation, Connection } from "../types";

const api = vi.hoisted(() => ({
  save: vi.fn(async (_layout: string, _ids: string[]) => {}),
  clear: vi.fn(async () => {}),
}));
const trm = vi.hoisted(() => ({
  claudeConversations: vi.fn(async (): Promise<Record<string, ClaudeConversation | null>> => ({})),
}));
vi.mock("./tauri", () => ({ sessionRestore: api, trm, tunnels: {} }));
vi.mock("@xterm/addon-serialize", () => ({ SerializeAddon: class {} }));
vi.mock("@tauri-apps/plugin-store", () => ({
  Store: { load: async () => ({ set: () => {}, save: () => {} }) },
}));

const conn = (id: string): Connection => ({
  id, label: id, host: "h", port: 22, username: "u",
  connectionType: "ssh", authType: "password", tags: [], createdAt: 0,
});

async function setup() {
  const { useAppStore } = await import("../store/appStore");
  const { useSettingsStore } = await import("../store/settingsStore");
  const persistence = await import("./sessionPersistence");
  const app = useAppStore.getState();
  const x = app.openSession(conn("x"));
  const y = app.openSession(conn("y"));
  persistence.startSessionPersistence();
  vi.advanceTimersByTime(300);
  expect(api.save.mock.lastCall?.[1]).toEqual([x, y]);
  api.save.mockClear();
  return { app, x, y, useSettingsStore, ...persistence };
}

const saved = () => JSON.parse(api.save.mock.lastCall![0]);

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("window", new EventTarget());
  trm.claudeConversations.mockReset().mockResolvedValue({});
  vi.resetModules();
  api.save.mockClear();
  api.clear.mockClear();
});
afterEach(() => { vi.useRealTimers(); });

test("a tab the user closes is saved promptly", async () => {
  const { app, x, y } = await setup();
  app.closeTab(x);
  vi.advanceTimersByTime(300);
  expect(api.save.mock.lastCall?.[1]).toEqual([y]);
});

test("remote closes wait 10s from the first one", async () => {
  const { app, x, y, markRemoteClose } = await setup();
  markRemoteClose(x);
  app.closePane(x);
  vi.advanceTimersByTime(6_000);
  markRemoteClose(y);
  app.closePane(y);
  vi.advanceTimersByTime(3_999);
  expect(api.save).not.toHaveBeenCalled();
  vi.advanceTimersByTime(1);
  expect(api.save.mock.lastCall?.[1]).toEqual([]);
});

test("a status change alone does not save", async () => {
  const { app, x } = await setup();
  app.setSessionStatus(x, "connected");
  vi.advanceTimersByTime(20_000);
  expect(api.save).not.toHaveBeenCalled();
});

test("turning the setting off clears saved data; turning it on saves again", async () => {
  const { app, x, y, useSettingsStore } = await setup();
  useSettingsStore.getState().setBehavior({ restoreSessions: "off" });
  expect(api.clear).toHaveBeenCalledOnce();
  app.setActiveSession(x);
  vi.advanceTimersByTime(20_000);
  expect(api.save).not.toHaveBeenCalled();
  useSettingsStore.getState().setBehavior({ restoreSessions: "ask" });
  vi.advanceTimersByTime(300);
  expect(api.save.mock.lastCall?.[1]).toEqual([x, y]);
});

test("input marks the active tab as used, at most once a minute", async () => {
  const { x, y } = await setup();
  const opened = Date.now() - 300;
  vi.advanceTimersByTime(3_600_000);
  window.dispatchEvent(new Event("keydown"));
  vi.advanceTimersByTime(300);
  expect(saved().lastUsedAt).toEqual({ [x]: opened, [y]: opened + 3_600_300 });
  window.dispatchEvent(new Event("pointerdown"));
  vi.advanceTimersByTime(300);
  expect(api.save).toHaveBeenCalledOnce();
});

test("a Claude conversation is saved, and forgotten only 30s after it ends", async () => {
  const { app } = await setup();
  const z = app.openSession({ ...conn("z"), connectionType: "trm" });
  const first = { id: "one", cwd: "/x" };
  trm.claudeConversations.mockResolvedValue({ [z]: first });
  await vi.advanceTimersByTimeAsync(6_000);
  expect(saved().claude).toEqual({ [z]: first });

  const second = { id: "two", cwd: "/x" };
  trm.claudeConversations.mockResolvedValue({ [z]: second });
  await vi.advanceTimersByTimeAsync(6_000);
  expect(saved().claude).toEqual({ [z]: second });

  trm.claudeConversations.mockResolvedValue({ [z]: null });
  await vi.advanceTimersByTimeAsync(30_000);
  expect(saved().claude).toEqual({ [z]: second });
  await vi.advanceTimersByTimeAsync(10_000);
  expect(saved().claude).toEqual({});
});

test("a restored tab that was never viewed keeps its conversation and age", async () => {
  const { useAppStore } = await import("../store/appStore");
  const { startSessionPersistence } = await import("./sessionPersistence");
  const claude = { id: "one", cwd: "/x" };
  const connection: Connection = { ...conn("z"), connectionType: "trm" };
  useAppStore.getState().restoreSessions({
    sessions: [{
      id: "z1", connectionId: "z", connection, status: "disconnected",
      openedAt: Date.now(), tabId: "z1", restored: true, lastUsedAt: 5, claude,
    }],
    tabLayouts: {},
    activeSessionId: "z1",
  });
  startSessionPersistence();
  await vi.advanceTimersByTimeAsync(60_000);
  expect(saved().claude).toEqual({ z1: claude });
  expect(saved().lastUsedAt).toEqual({ z1: 5 });
});
