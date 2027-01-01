import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import {
  Category, Connection, Group, PaneNode, Session, SessionStatus,
  TailscaleStatus, TunnelConfig, TunnelRuntime, TunnelStatus,
} from "../types";
import { tunnels as tunnelsApi } from "../utils/tauri";
import { SessionLayout } from "../utils/sessionSnapshot";
import {
  countLeaves, firstLeafSessionId, insertSplit, removeLeaf, updateRatio,
} from "../utils/paneTree";

interface AppState {
  // Data
  connections: Connection[];
  groups: Group[];
  categories: Category[];
  sessions: Session[];
  activeSessionId: string | null;
  tabLayouts: Record<string, PaneNode>;

  // Tunnels
  tunnelConfigs: TunnelConfig[];
  tunnelRuntimes: Record<string, TunnelRuntime>;

  /** Null until a group is synced, and whenever the last check failed. */
  tailscale: TailscaleStatus | null;

  // UI
  searchQuery: string;
  selectedGroupId: string | null;
  sidebarWidth: number;

  // Actions
  loadConnections: () => Promise<void>;
  loadGroups: () => Promise<void>;
  loadCategories: () => Promise<void>;
  addConnection: (conn: Omit<Connection, "id" | "createdAt">) => Promise<Connection>;
  updateConnection: (conn: Connection) => Promise<void>;
  deleteConnection: (id: string) => Promise<void>;
  addGroup: (group: Omit<Group, "id">) => Promise<Group>;
  updateGroup: (group: Group) => Promise<void>;
  deleteGroup: (id: string) => Promise<void>;
  syncTailscale: () => Promise<void>;
  addCategory: (cat: { name: string }) => Promise<Category>;
  updateCategory: (cat: Category) => Promise<void>;
  deleteCategory: (id: string) => Promise<void>;

  loadTunnelConfigs: () => Promise<void>;
  addTunnelConfig: (params: { name: string; jumpHostId: string; remoteHost: string; remotePort: number; localPort: number }) => Promise<TunnelConfig>;
  editTunnelConfig: (config: { id: string; name: string; jumpHostId: string; remoteHost: string; remotePort: number; localPort: number }) => Promise<void>;
  deleteTunnelConfig: (id: string) => Promise<void>;
  connectTunnel: (configId: string) => Promise<void>;
  disconnectTunnel: (configId: string) => Promise<void>;
  updateTunnelRuntime: (id: string, patch: Partial<TunnelRuntime>) => void;
  clearTunnelRuntime: (id: string) => void;

  openSession: (connection: Connection) => string;
  restoreSessions: (layout: SessionLayout) => void;
  closeTab: (primarySessionId: string) => void;
  setSessionStatus: (sessionId: string, status: SessionStatus, error?: string) => void;
  setSessionNote: (sessionId: string, note?: string) => void;
  setActiveSession: (sessionId: string | null) => void;

  splitPane: (sessionId: string, direction: "vertical" | "horizontal") => void;
  closePane: (sessionId: string) => void;
  setPaneRatio: (path: ("first" | "second")[], ratio: number) => void;

  setSearchQuery: (q: string) => void;
  setSelectedGroup: (id: string | null) => void;
}

function resolveJumpHostParams(conn: Connection, groups: Group[]) {
  let { username, authType, credentialRef, privateKeyPath } = conn;
  if (conn.useGroupCredentials && conn.groupId) {
    const group = groups.find((g) => g.id === conn.groupId);
    if (group?.username) {
      username = group.username;
      authType = group.authType ?? "password";
      credentialRef = group.credentialRef;
      privateKeyPath = group.privateKeyPath;
    }
  }
  return { host: conn.host, port: conn.port, username, authType, credentialRef, privateKeyPath };
}

export const useAppStore = create<AppState>((set, get) => ({
  connections: [],
  groups: [],
  categories: [],
  sessions: [],
  tunnelConfigs: [],
  tunnelRuntimes: {},
  tailscale: null,
  activeSessionId: null,
  tabLayouts: {},
  searchQuery: "",
  selectedGroupId: null,
  sidebarWidth: 260,

  loadConnections: async () => {
    const connections = await invoke<Connection[]>("list_connections");
    set({ connections });
  },

  loadGroups: async () => {
    const groups = await invoke<Group[]>("list_groups");
    set({ groups });
  },

  loadCategories: async () => {
    const categories = await invoke<Category[]>("list_categories");
    set({ categories });
  },

  addConnection: async (conn) => {
    const added = await invoke<Connection>("add_connection", { connection: conn });
    set((s) => ({ connections: [...s.connections, added] }));
    return added;
  },

  updateConnection: async (conn) => {
    const updated = await invoke<Connection>("update_connection", { connection: conn });
    set((s) => ({ connections: s.connections.map((c) => (c.id === updated.id ? updated : c)) }));
  },

  deleteConnection: async (id) => {
    await invoke("delete_connection", { id });
    set((s) => ({ connections: s.connections.filter((c) => c.id !== id) }));
  },

  addGroup: async (group) => {
    const added = await invoke<Group>("add_group", { group });
    set((s) => ({ groups: [...s.groups, added] }));
    return added;
  },

  updateGroup: async (group) => {
    const updated = await invoke<Group>("update_group", { group });
    set((s) => ({ groups: s.groups.map((g) => (g.id === updated.id ? updated : g)) }));
  },

  deleteGroup: async (id) => {
    await invoke("delete_group", { id });
    set((s) => ({
      groups: s.groups.filter((g) => g.id !== id),
      connections: s.connections.map((c) =>
        c.groupId === id ? { ...c, groupId: undefined } : c
      ),
    }));
  },

  syncTailscale: async () => {
    try {
      const { changed, ...tailscale } =
        await invoke<TailscaleStatus & { changed: boolean }>("sync_tailscale");
      set({ tailscale });
      if (changed) await Promise.all([get().loadConnections(), get().loadGroups()]);
    } catch (err) {
      console.error(err);
      set({ tailscale: null });
    }
  },

  addCategory: async (cat) => {
    const added = await invoke<Category>("add_category", { category: cat });
    set((s) => ({ categories: [...s.categories, added] }));
    return added;
  },

  updateCategory: async (cat) => {
    const updated = await invoke<Category>("update_category", { category: cat });
    set((s) => ({ categories: s.categories.map((c) => (c.id === updated.id ? updated : c)) }));
  },

  deleteCategory: async (id) => {
    await invoke("delete_category", { id });
    set((s) => ({
      categories: s.categories.filter((c) => c.id !== id),
      groups: s.groups.map((g) => g.categoryId === id ? { ...g, categoryId: undefined } : g),
    }));
  },

  loadTunnelConfigs: async () => {
    const configs = await tunnelsApi.listConfigs();
    set({ tunnelConfigs: configs });
  },

  addTunnelConfig: async ({ name, jumpHostId, remoteHost, remotePort, localPort }) => {
    const displayName = name.trim() || `${remoteHost}:${remotePort}`;
    const cfg = await tunnelsApi.addConfig({ name: displayName, jumpHostId, remoteHost, remotePort, localPort });
    set((s) => ({ tunnelConfigs: [...s.tunnelConfigs, cfg] }));
    return cfg;
  },

  editTunnelConfig: async (config) => {
    const updated = await tunnelsApi.updateConfig(config);
    set((s) => ({ tunnelConfigs: s.tunnelConfigs.map((c) => c.id === updated.id ? updated : c) }));
  },

  deleteTunnelConfig: async (id) => {
    await tunnelsApi.deleteConfig(id);
    set((s) => {
      const tunnelRuntimes = { ...s.tunnelRuntimes };
      delete tunnelRuntimes[id];
      return { tunnelConfigs: s.tunnelConfigs.filter((c) => c.id !== id), tunnelRuntimes };
    });
  },

  connectTunnel: async (configId) => {
    const { tunnelConfigs, connections, groups } = get();
    const cfg = tunnelConfigs.find((c) => c.id === configId);
    if (!cfg) throw new Error("Tunnel config not found");
    const jumpConn = connections.find((c) => c.id === cfg.jumpHostId);
    if (!jumpConn) throw new Error("Jump host connection not found");
    const jumpHostParams = resolveJumpHostParams(jumpConn, groups);
    set((s) => ({ tunnelRuntimes: { ...s.tunnelRuntimes, [configId]: { status: "connecting" as TunnelStatus } } }));
    await tunnelsApi.open({ id: configId, name: cfg.name, jumpHostParams, localPort: cfg.localPort, remoteHost: cfg.remoteHost, remotePort: cfg.remotePort });
  },

  disconnectTunnel: async (id) => {
    await tunnelsApi.close(id);
    set((s) => ({ tunnelRuntimes: { ...s.tunnelRuntimes, [id]: { status: "stopped" as TunnelStatus } } }));
  },

  updateTunnelRuntime: (id, patch) => {
    set((s) => ({
      tunnelRuntimes: { ...s.tunnelRuntimes, [id]: { ...s.tunnelRuntimes[id], ...patch } },
    }));
  },

  clearTunnelRuntime: (id) => {
    set((s) => {
      const tunnelRuntimes = { ...s.tunnelRuntimes };
      delete tunnelRuntimes[id];
      return { tunnelRuntimes };
    });
  },

  openSession: (connection) => {
    const sessionId = `${connection.id}-${Date.now()}`;
    const session: Session = {
      id: sessionId,
      connectionId: connection.id,
      connection,
      status: "connecting",
      openedAt: Date.now(),
      tabId: sessionId,
    };
    set((s) => ({ sessions: [...s.sessions, session], activeSessionId: sessionId }));
    return sessionId;
  },

  restoreSessions: ({ sessions, tabLayouts, activeSessionId }) => {
    set({ sessions, tabLayouts, activeSessionId });
  },

  closeTab: (primaryId) => {
    set((s) => {
      const sessions = s.sessions.filter((sess) => sess.id !== primaryId && sess.tabId !== primaryId);
      const tabLayouts = { ...s.tabLayouts };
      delete tabLayouts[primaryId];
      const activeOwned =
        s.activeSessionId === primaryId ||
        s.sessions.find((sess) => sess.id === s.activeSessionId)?.tabId === primaryId;
      const activeSessionId = activeOwned
        ? ([...sessions].reverse().find((sess) => sess.tabId === sess.id)?.id ?? null)
        : s.activeSessionId;
      return { sessions, tabLayouts, activeSessionId };
    });
  },

  setSessionStatus: (sessionId, status, error) => {
    set((s) => ({
      sessions: s.sessions.map((sess) =>
        sess.id === sessionId ? { ...sess, status, error } : sess
      ),
    }));
  },

  setSessionNote: (sessionId, note) => {
    set((s) => ({
      sessions: s.sessions.map((sess) =>
        sess.id === sessionId ? { ...sess, note } : sess
      ),
    }));
  },

  setActiveSession: (sessionId) => set({ activeSessionId: sessionId }),

  splitPane: (sessionId, direction) => {
    set((s) => {
      const session = s.sessions.find((sess) => sess.id === sessionId);
      if (!session) return {};

      const tabId = session.tabId ?? sessionId;
      const baseRoot: PaneNode = s.tabLayouts[tabId] ?? { type: "leaf", sessionId: tabId };

      if (countLeaves(baseRoot) >= 4) return {};

      const newSessionId = `${session.connection.id}-${Date.now()}`;
      const newSession: Session = {
        id: newSessionId,
        connectionId: session.connection.id,
        connection: session.connection,
        status: "connecting",
        openedAt: Date.now(),
        tabId,
      };

      const newRoot = insertSplit(baseRoot, sessionId, direction, newSessionId);

      return {
        sessions: [...s.sessions, newSession],
        tabLayouts: { ...s.tabLayouts, [tabId]: newRoot },
        activeSessionId: newSessionId,
      };
    });
  },

  closePane: (sessionId) => {
    set((s) => {
      const session = s.sessions.find((sess) => sess.id === sessionId);
      const tabId = session?.tabId ?? sessionId;
      const isPrimary = sessionId === tabId;

      if (isPrimary) {
        const currentTree = s.tabLayouts[sessionId];

        if (!currentTree) {
          // Single-pane tab — close entirely
          const sessions = s.sessions.filter((sess) => sess.id !== sessionId);
          const tabLayouts = { ...s.tabLayouts };
          delete tabLayouts[sessionId];
          const activeSessionId = s.activeSessionId === sessionId
            ? ([...sessions].reverse().find((sess) => sess.tabId === sess.id)?.id ?? null)
            : s.activeSessionId;
          return { sessions, tabLayouts, activeSessionId };
        }

        // Has split — remove this pane leaf, promote first remaining as new primary
        const newRoot = removeLeaf(currentTree, sessionId);
        if (!newRoot) {
          // Fallback: tree somehow emptied, close the tab
          const sessions = s.sessions.filter((sess) => sess.id !== sessionId && sess.tabId !== sessionId);
          const tabLayouts = { ...s.tabLayouts };
          delete tabLayouts[sessionId];
          return { sessions, tabLayouts, activeSessionId: null };
        }

        const newPrimaryId = firstLeafSessionId(newRoot);
        const sessions = s.sessions
          .filter((sess) => sess.id !== sessionId)
          .map((sess) => sess.tabId === sessionId ? { ...sess, tabId: newPrimaryId } : sess);
        const tabLayouts = { ...s.tabLayouts };
        delete tabLayouts[sessionId];
        if (newRoot.type === "split") {
          tabLayouts[newPrimaryId] = newRoot;
        }
        const activeSessionId = s.activeSessionId === sessionId ? newPrimaryId : s.activeSessionId;
        return { sessions, tabLayouts, activeSessionId };
      } else {
        const sessions = s.sessions.filter((sess) => sess.id !== sessionId);
        const current = s.tabLayouts[tabId];
        const newRoot = current ? removeLeaf(current, sessionId) : null;
        const tabLayouts = { ...s.tabLayouts };
        if (newRoot?.type === "split") {
          tabLayouts[tabId] = newRoot;
        } else {
          delete tabLayouts[tabId];
        }
        const activeSessionId = s.activeSessionId === sessionId ? tabId : s.activeSessionId;
        return { sessions, tabLayouts, activeSessionId };
      }
    });
  },

  setPaneRatio: (path, ratio) => {
    set((s) => {
      const activeTabId = s.sessions.find((sess) => sess.id === s.activeSessionId)?.tabId ?? s.activeSessionId;
      if (!activeTabId || !s.tabLayouts[activeTabId]) return {};
      return {
        tabLayouts: { ...s.tabLayouts, [activeTabId]: updateRatio(s.tabLayouts[activeTabId], path, ratio) },
      };
    });
  },

  setSearchQuery: (q) => set({ searchQuery: q }),
  setSelectedGroup: (id) => set({ selectedGroupId: id }),
}));
