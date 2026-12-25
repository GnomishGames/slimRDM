import type { ClaudeConversation } from "../types";

// A `claude` invocation that ends the line, optionally after other commands.
const CLAUDE_COMMAND = /^(?:(.*?)\s*(?:&&|\|\||;)\s*)?claude(?:\.exe|\.cmd)?(?:\s+(.*))?$/i;
const TOKEN = /(?:"[^"]*"|'[^']*'|[^\s"'])+/g;

/** Flags that choose a conversation, which `--resume <id>` replaces. */
const CONVERSATION_FLAGS = new Set([
  "-c", "--continue", "-r", "--resume", "--session-id", "--from-pr", "--fork-session",
]);
const FLAGS_WITHOUT_VALUE = new Set([
  "--dangerously-skip-permissions", "--allow-dangerously-skip-permissions", "--verbose",
  "--ide", "--chrome", "--no-chrome", "--strict-mcp-config", "--safe-mode", "--bare",
]);
const FLAGS_WITH_MANY_VALUES = new Set([
  "--add-dir", "--allowedTools", "--allowed-tools", "--disallowedTools", "--disallowed-tools",
  "--mcp-config", "--tools", "--betas",
]);

/** Keep a command's flags, but not its opening prompt: resuming would send that again. */
function keepFlags(args: string): string[] {
  const kept: string[] = [];
  let valuesLeft = 0;
  let keeping = false;
  for (const token of args.match(TOKEN) ?? []) {
    if (/^(?:&&?|\|\|?|;)$/.test(token)) break;
    if (token.startsWith("-")) {
      const name = token.split("=")[0];
      keeping = !CONVERSATION_FLAGS.has(name);
      valuesLeft = token.includes("=") || FLAGS_WITHOUT_VALUE.has(name) ? 0
        : FLAGS_WITH_MANY_VALUES.has(name) ? Infinity : 1;
      if (keeping) kept.push(token);
    } else if (valuesLeft > 0) {
      valuesLeft--;
      if (keeping) kept.push(token);
    }
  }
  return kept;
}

/** Null when the path can't be quoted safely for the shell. */
function cdCommand(cwd: string, shellPath: string | undefined, windows: boolean): string | null {
  if (/[\x00-\x1f\x7f]/.test(cwd)) return null;
  const shell = (shellPath || (windows ? "powershell.exe" : "sh")).toLowerCase();
  if (/cmd\.exe$/.test(shell)) return /["%]/.test(cwd) ? null : `cd /d "${cwd}"`;
  if (/(?:powershell|pwsh)\.exe$/.test(shell)) {
    // PowerShell also treats typographic single quotes as quotes.
    return `Set-Location -LiteralPath '${cwd.replace(/['\u2018-\u201b]/g, "$&$&")}'`;
  }
  return `cd '${cwd.replace(/'/g, "'\\''")}'`;
}

/**
 * Startup commands that reopen `claude`'s conversation in the folder it belongs to.
 * They replace the connection's own `claude` command, keeping its flags. Anything after
 * that command was typed into Claude, and is already part of the conversation.
 */
export function resumeCommands(
  startupCommands: string | undefined,
  claude: ClaudeConversation,
  shellPath: string | undefined,
  windows: boolean,
): string {
  const lines: string[] = [];
  let flags: string[] = [];
  for (const line of (startupCommands ?? "").split(/\r?\n/).map((l) => l.trim()).filter(Boolean)) {
    const match = line.match(CLAUDE_COMMAND);
    if (!match) {
      lines.push(line);
      continue;
    }
    if (match[1]) lines.push(match[1]);
    flags = keepFlags(match[2] ?? "");
    break;
  }
  const cd = cdCommand(claude.cwd, shellPath, windows);
  if (cd) lines.push(cd);
  lines.push(["claude", "--resume", claude.id, ...flags].join(" "));
  return lines.join("\n");
}
