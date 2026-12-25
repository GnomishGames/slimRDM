import { expect, test } from "vitest";
import { resumeCommands } from "./claudeResume";

const id = "357ac774-036b-4b2d-b2a0-7c873637abaa";
const conv = { id, cwd: "C:\\apps\\x" };
const cd = "Set-Location -LiteralPath 'C:\\apps\\x'";
const resume = (startup?: string) => resumeCommands(startup, conv, undefined, true).split("\n");

test("replaces the claude command, keeping its flags and the commands before it", () => {
  expect(resume("claude")).toEqual([cd, `claude --resume ${id}`]);
  expect(resume("$env:A=1\r\nclaude --model opus --dangerously-skip-permissions")).toEqual([
    "$env:A=1", cd, `claude --resume ${id} --model opus --dangerously-skip-permissions`,
  ]);
  expect(resume("cd C:\\apps && claude.exe --verbose")).toEqual([
    "cd C:\\apps", cd, `claude --resume ${id} --verbose`,
  ]);
});

test("adds the command when Claude was started by hand", () => {
  expect(resume()).toEqual([cd, `claude --resume ${id}`]);
  expect(resume("cd claude-notes")).toEqual(["cd claude-notes", cd, `claude --resume ${id}`]);
});

test("does not send an opening prompt again", () => {
  expect(resume('claude "fix the bug" --model opus "and test"\nyes do it')).toEqual([
    cd, `claude --resume ${id} --model opus`,
  ]);
  expect(resume('claude --dangerously-skip-permissions "fix it"').slice(-1)[0])
    .toBe(`claude --resume ${id} --dangerously-skip-permissions`);
});

test("drops flags that pick another conversation", () => {
  for (const f of ["-c", "--continue", "--resume abc", "-r", "--resume=abc", "--session-id abc --fork-session"]) {
    expect(resume(`claude ${f} --model opus`).slice(-1)[0]).toBe(`claude --resume ${id} --model opus`);
  }
});

test("keeps every value of a list flag, so tool limits still apply", () => {
  expect(resume('claude --disallowedTools Bash "Edit(*)" --model opus').slice(-1)[0])
    .toBe(`claude --resume ${id} --disallowedTools Bash "Edit(*)" --model opus`);
});

test("quotes the folder for each shell", () => {
  const first = (cwd: string, shell: string | undefined, windows: boolean) =>
    resumeCommands(undefined, { id, cwd }, shell, windows).split("\n")[0];
  expect(first("C:\\it's", undefined, true)).toBe("Set-Location -LiteralPath 'C:\\it''s'");
  expect(first("C:\\a b", "C:\\Windows\\cmd.exe", true)).toBe('cd /d "C:\\a b"');
  expect(first("/it's", undefined, false)).toBe("cd '/it'\\''s'");
  expect(first("/a\nrm x", "/bin/bash", false)).toBe(`claude --resume ${id}`);
});
