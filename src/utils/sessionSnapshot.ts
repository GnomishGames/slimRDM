import type { ClaudeConversation, Connection, PaneNode, Session } from "../types";
import { collectLeafSessionIds, firstLeafSessionId, removeLeaf } from "./paneTree";

/** What survives a restart: which connections were open, and how they were laid out. */
export interface SessionSnapshot {
  version: 1;
  /** Pane tree of each tab, in tab order. */
  tabs: PaneNode[];
  /** Session id → connection id. Connections are looked up again on restore. */
  connectionIds: Record<string, string>;
  activeSessionId: string | null;
  /** Session id → when it was last used (ms). */
  lastUsedAt?: Record<string, number>;
  /** Session id → the Claude Code conversation it was running. */
  claude?: Record<string, ClaudeConversation>;
}

/** What is known about open sessions beyond the app store. */
export interface SessionActivity {
  lastUsedAt: ReadonlyMap<string, number>;
  claude: ReadonlyMap<string, ClaudeConversation>;
}

export interface SessionLayout {
  sessions: Session[];
  tabLayouts: Record<string, PaneNode>;
  activeSessionId: string | null;
}

export function takeSnapshot(
  { sessions, tabLayouts, activeSessionId }: SessionLayout,
  activity: SessionActivity,
): SessionSnapshot {
  return {
    version: 1,
    tabs: sessions
      .filter((s) => s.tabId === s.id)
      .map((s) => tabLayouts[s.id] ?? { type: "leaf", sessionId: s.id }),
    connectionIds: Object.fromEntries(sessions.map((s) => [s.id, s.connectionId])),
    activeSessionId,
    lastUsedAt: Object.fromEntries(
      sessions.map((s) => [s.id, activity.lastUsedAt.get(s.id) ?? s.lastUsedAt ?? s.openedAt]),
    ),
    claude: Object.fromEntries(
      sessions.flatMap((s) => {
        const conversation = activity.claude.get(s.id);
        return conversation ? [[s.id, conversation]] : [];
      }),
    ),
  };
}

/** Returns null for anything this version can't restore, including corrupt JSON. */
export function parseSnapshot(json: string | null): SessionSnapshot | null {
  if (!json) return null;
  try {
    const snap = JSON.parse(json);
    return snap?.version === 1 && Array.isArray(snap.tabs) && snap.connectionIds ? snap : null;
  } catch {
    return null;
  }
}

export const STALE_AFTER_DAYS = 3;

/**
 * Forget sessions that were open but no longer in use. Age is measured from the most
 * recent use of any session, not from now, so time spent with the app closed — a
 * holiday, say — never makes the whole workspace stale.
 */
export function dropStale(snapshot: SessionSnapshot): SessionSnapshot {
  const used = snapshot.lastUsedAt ?? {};
  const cutoff = Math.max(...Object.values(used)) - STALE_AFTER_DAYS * 24 * 60 * 60 * 1000;
  return {
    ...snapshot,
    connectionIds: Object.fromEntries(
      Object.entries(snapshot.connectionIds).filter(([id]) => !(used[id] < cutoff)),
    ),
  };
}

/**
 * Rebuild sessions from a snapshot, dropping panes whose connection was deleted.
 * Session ids are reused: saved scrollback is filed under them.
 */
export function restoreSnapshot(snapshot: SessionSnapshot, connections: Connection[]): SessionLayout {
  const byId = new Map(connections.map((c) => [c.id, c]));
  const sessions: Session[] = [];
  const tabLayouts: Record<string, PaneNode> = {};

  for (const tab of snapshot.tabs) {
    let root: PaneNode | null = tab;
    for (const id of collectLeafSessionIds(tab)) {
      if (root && !byId.has(snapshot.connectionIds[id])) root = removeLeaf(root, id);
    }
    if (!root) continue;

    const tabId = firstLeafSessionId(root);
    if (root.type === "split") tabLayouts[tabId] = root;
    for (const id of collectLeafSessionIds(root)) {
      const connection = byId.get(snapshot.connectionIds[id])!;
      sessions.push({
        id,
        connectionId: connection.id,
        connection,
        status: "disconnected",
        openedAt: Date.now(),
        tabId,
        restored: true,
        lastUsedAt: snapshot.lastUsedAt?.[id],
        claude: snapshot.claude?.[id],
      });
    }
  }

  const activeSessionId = sessions.some((s) => s.id === snapshot.activeSessionId)
    ? snapshot.activeSessionId
    : sessions[0]?.id ?? null;
  return { sessions, tabLayouts, activeSessionId };
}

export const SAVE_DELAY_MS = 300;
export const REMOTE_CLOSE_DELAY_MS = 10_000;

/**
 * How long to wait before saving a changed layout. A graceful reboot kills shells
 * and connections before it kills us, and each one closes its own pane; saving
 * those closes promptly would empty the snapshot moments before it is needed.
 */
export function saveDelay(savedIds: string[], currentIds: string[], remoteClosed: ReadonlySet<string>): number {
  const current = new Set(currentIds);
  return savedIds.some((id) => !current.has(id) && remoteClosed.has(id))
    ? REMOTE_CLOSE_DELAY_MS
    : SAVE_DELAY_MS;
}
