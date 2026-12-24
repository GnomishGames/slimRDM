import { SerializeAddon } from "@xterm/addon-serialize";
import type { Terminal } from "@xterm/xterm";
import type { ClaudeConversation } from "../types";
import { useAppStore } from "../store/appStore";
import { useSettingsStore } from "../store/settingsStore";
import { REMOTE_CLOSE_DELAY_MS, saveDelay, takeSnapshot } from "./sessionSnapshot";
import { sessionRestore, trm } from "./tauri";

// ── Layout ─────────────────────────────────────────────────

const remoteClosed = new Set<string>();

/** Record that a pane is closing because its connection ended, not by user request. */
export function markRemoteClose(sessionId: string) {
  remoteClosed.add(sessionId);
}

const USED_RESOLUTION_MS = 60_000;
const CLAUDE_POLL_MS = 5_000;
/** A shutdown can kill Claude before it kills us; that must not look like quitting it. */
const CLAUDE_GONE_MS = 30_000;

/**
 * Keep the saved layout in step with the open sessions. Start only once the
 * previous snapshot has been restored or discarded — this overwrites it.
 */
export function startSessionPersistence() {
  let savedJson = "";
  let savedIds: string[] = [];
  let timer: ReturnType<typeof setTimeout> | null = null;
  let timerDelay = 0;

  const lastUsedAt = new Map<string, number>();
  const claude = new Map<string, ClaudeConversation>();
  const claudeGoneSince = new Map<string, number>();
  // Restored tabs that haven't been viewed run nothing yet, so carry theirs over.
  for (const s of useAppStore.getState().sessions) if (s.claude) claude.set(s.id, s.claude);

  const snapshotNow = () => takeSnapshot(useAppStore.getState(), { lastUsedAt, claude });

  const cancel = () => {
    if (timer) clearTimeout(timer);
    timer = null;
  };

  const save = () => {
    timer = null;
    const snapshot = snapshotNow();
    savedJson = JSON.stringify(snapshot);
    savedIds = Object.keys(snapshot.connectionIds);
    remoteClosed.clear();
    for (const map of [lastUsedAt, claude, claudeGoneSince]) {
      for (const id of map.keys()) if (!(id in snapshot.connectionIds)) map.delete(id);
    }
    sessionRestore.save(savedJson, savedIds).catch(console.error);
  };

  const schedule = () => {
    if (useSettingsStore.getState().behavior.restoreSessions === "off") return;
    const snapshot = snapshotNow();
    if (JSON.stringify(snapshot) === savedJson) {
      cancel();
      return;
    }
    const delay = saveDelay(savedIds, Object.keys(snapshot.connectionIds), remoteClosed);
    // Let a pending remote-close wait run out rather than restarting it on every
    // later change, or a busy session would postpone saving indefinitely.
    if (timer && delay === REMOTE_CLOSE_DELAY_MS && timerDelay === delay) return;
    cancel();
    timerDelay = delay;
    timer = setTimeout(save, delay);
  };

  /** Using the app uses the tab in front, whatever kind of session it is. */
  const markUsed = () => {
    const { activeSessionId } = useAppStore.getState();
    const now = Date.now();
    if (!activeSessionId || now - (lastUsedAt.get(activeSessionId) ?? 0) < USED_RESOLUTION_MS) return;
    lastUsedAt.set(activeSessionId, now);
    schedule();
  };
  window.addEventListener("keydown", markUsed, true);
  window.addEventListener("pointerdown", markUsed, true);

  let polling = false;
  const pollClaude = async () => {
    const { sessions } = useAppStore.getState();
    if (
      polling ||
      useSettingsStore.getState().behavior.restoreSessions === "off" ||
      !sessions.some((s) => s.connection.connectionType === "trm")
    ) return;
    polling = true;
    try {
      const now = Date.now();
      for (const [id, conversation] of Object.entries(await trm.claudeConversations())) {
        if (conversation) {
          claude.set(id, conversation);
          claudeGoneSince.delete(id);
        } else if (claude.has(id)) {
          const since = claudeGoneSince.get(id) ?? now;
          claudeGoneSince.set(id, since);
          if (now - since >= CLAUDE_GONE_MS) {
            claude.delete(id);
            claudeGoneSince.delete(id);
          }
        }
      }
      schedule();
    } catch (err) {
      console.error(err);
    } finally {
      polling = false;
    }
  };
  setInterval(pollClaude, CLAUDE_POLL_MS);

  useAppStore.subscribe((state, prev) => {
    if (state.activeSessionId !== prev.activeSessionId) markUsed();
    if (
      state.sessions !== prev.sessions ||
      state.tabLayouts !== prev.tabLayouts ||
      state.activeSessionId !== prev.activeSessionId
    ) schedule();
  });

  useSettingsStore.subscribe((state, prev) => {
    const mode = state.behavior.restoreSessions;
    if (mode === prev.behavior.restoreSessions) return;
    if (mode === "off") {
      cancel();
      savedJson = "";
      savedIds = [];
      sessionRestore.clear().catch(console.error);
    } else {
      schedule();
    }
  });

  schedule();
}

// ── Scrollback ─────────────────────────────────────────────

const MAX_SAVED_LINES = 5000;
const IDLE_MS = 3_000;
const MAX_UNSAVED_MS = 30_000;

/**
 * Save a terminal's scrollback once output pauses, or every 30s while it doesn't.
 * Returns a function that stops saving.
 */
export function persistScrollback(term: Terminal, sessionId: string): () => void {
  const serializer = new SerializeAddon();
  term.loadAddon(serializer);

  let dirtySince: number | null = null;
  let lastOutput = 0;
  const onOutput = term.onWriteParsed(() => {
    lastOutput = Date.now();
    dirtySince ??= lastOutput;
  });

  const interval = setInterval(() => {
    if (dirtySince === null) return;
    const now = Date.now();
    if (now - lastOutput < IDLE_MS && now - dirtySince < MAX_UNSAVED_MS) return;
    const { behavior, logging } = useSettingsStore.getState();
    if (behavior.restoreSessions === "off") return;
    dirtySince = null;
    // Modes and the alternate screen belong to programs that won't be running
    // after a restore; replaying them would leave e.g. mouse tracking stuck on.
    const text = serializer.serialize({
      scrollback: MAX_SAVED_LINES,
      excludeModes: true,
      excludeAltBuffer: true,
    });
    sessionRestore.saveScrollback(sessionId, text, logging.redactionPatterns).catch(console.error);
  }, 1_000);

  return () => {
    clearInterval(interval);
    onOutput.dispose();
  };
}

/** Write a restored session's saved scrollback into its new terminal. */
export async function replayScrollback(term: Terminal, sessionId: string) {
  const text = await sessionRestore.loadScrollback(sessionId).catch((err) => {
    console.error(err);
    return null;
  });
  if (!text) return;
  term.write(text);
  term.writeln("\x1b[0m\r\n\x1b[2m── Restored from previous session ──\x1b[0m");
}
