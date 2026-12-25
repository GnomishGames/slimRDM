//! Claude session journal → Obsidian.
//!
//! Ingests Claude Code's own JSONL transcripts (`~/.claude/projects/<dir>/<uuid>.jsonl`)
//! and renders readable per-session markdown notes into `Sessions/<YYYY>/<MM>/`. SlimRDM
//! only ingests and structures; Cosmos (obsummarizer) summarizes them into project
//! pages and daily notes.

use chrono::{DateTime, Local};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::commands::logging::{sessions_dir, write_atomic};

/// One rendered turn of a Claude conversation.
#[derive(Debug, Clone, PartialEq)]
pub enum Turn {
    User(String),
    Assistant(String),
    Tool { name: String, summary: String },
}

/// A parsed Claude Code session ready to render.
#[derive(Debug, Clone)]
pub struct ClaudeSession {
    pub session_id: String,
    /// Working directory the session started in, verbatim.
    pub cwd: String,
    /// Project derived from `cwd` (see `project_from_cwd`); empty when the cwd names none.
    pub project: String,
    pub git_branch: Option<String>,
    pub model: Option<String>,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    pub turns: Vec<Turn>,
}

/// The project a cwd belongs to: the folder directly under an `apps` root, so
/// `C:\Apps\NLM\lab` is `NLM`, not `lab`. Empty for the apps root itself and for a
/// home folder (`C:\Users\<name>`), which say where a shell opened, not what was
/// worked on; otherwise the last component. Cosmos refines this from the transcript.
fn project_from_cwd(cwd: &str) -> String {
    let segs: Vec<&str> = cwd.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
    if let Some(i) = segs.iter().position(|s| s.eq_ignore_ascii_case("apps")) {
        return segs.get(i + 1).map(|s| s.to_string()).unwrap_or_default();
    }
    if segs.len() == 3 && segs[1].eq_ignore_ascii_case("users") {
        return String::new();
    }
    segs.last().map(|s| s.to_string()).unwrap_or_default()
}

/// Compact one-line summary of a tool_use block: prefer the salient input field.
fn tool_summary(input: &Value) -> String {
    let pick = ["command", "file_path", "path", "pattern", "url", "query"]
        .iter()
        .find_map(|k| input.get(*k).and_then(|v| v.as_str()));
    let s = pick.unwrap_or("").trim();
    let s = s.replace('\n', " ");
    if s.chars().count() > 100 {
        format!("{}…", s.chars().take(100).collect::<String>())
    } else {
        s
    }
}

fn parse_ts(v: &Value) -> Option<DateTime<Local>> {
    v.get("timestamp")
        .and_then(|t| t.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Local))
}

/// Parse a Claude Code JSONL transcript into an ordered session. Returns `None` when the
/// transcript has no renderable turns. Malformed lines and sidechain/metadata events are
/// skipped individually.
pub fn parse_session(jsonl: &str) -> Option<ClaudeSession> {
    let mut turns: Vec<Turn> = Vec::new();
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut model: Option<String> = None;
    let mut start: Option<DateTime<Local>> = None;
    let mut end: Option<DateTime<Local>> = None;

    for line in jsonl.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let obj: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if obj.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }

        // Capture session-level metadata from any event that carries it.
        if session_id.is_none() {
            if let Some(s) = obj.get("sessionId").and_then(|v| v.as_str()) {
                session_id = Some(s.to_string());
            }
        }
        if let Some(c) = obj.get("cwd").and_then(|v| v.as_str()) {
            cwd = Some(c.to_string());
        }
        if let Some(b) = obj.get("gitBranch").and_then(|v| v.as_str()) {
            if !b.is_empty() {
                git_branch = Some(b.to_string());
            }
        }

        let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ty {
            "user" => {
                // A string content is a real prompt; a list is a tool_result turn → skip.
                if let Some(text) = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_str())
                {
                    let t = text.trim();
                    if !t.is_empty() {
                        turns.push(Turn::User(t.to_string()));
                        if let Some(ts) = parse_ts(&obj) {
                            start.get_or_insert(ts);
                            end = Some(ts);
                        }
                    }
                }
            }
            "assistant" => {
                if let Some(m) = obj.get("message") {
                    if let Some(md) = m.get("model").and_then(|v| v.as_str()) {
                        if md != "<synthetic>" && model.is_none() {
                            model = Some(md.to_string());
                        }
                    }
                    if let Some(blocks) = m.get("content").and_then(|c| c.as_array()) {
                        for b in blocks {
                            match b.get("type").and_then(|v| v.as_str()) {
                                Some("text") => {
                                    if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                                        let t = t.trim();
                                        if !t.is_empty() {
                                            turns.push(Turn::Assistant(t.to_string()));
                                        }
                                    }
                                }
                                Some("tool_use") => {
                                    let name = b
                                        .get("name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("tool")
                                        .to_string();
                                    let summary = b
                                        .get("input")
                                        .map(tool_summary)
                                        .unwrap_or_default();
                                    turns.push(Turn::Tool { name, summary });
                                }
                                _ => {} // thinking and others skipped
                            }
                        }
                    }
                }
                if let Some(ts) = parse_ts(&obj) {
                    start.get_or_insert(ts);
                    end = Some(ts);
                }
            }
            _ => {} // metadata events skipped
        }
    }

    if turns.is_empty() {
        return None;
    }
    let cwd = cwd.unwrap_or_default();
    let now = Local::now();
    Some(ClaudeSession {
        session_id: session_id.unwrap_or_else(|| "unknown".to_string()),
        project: project_from_cwd(&cwd),
        cwd,
        git_branch,
        model,
        start: start.unwrap_or(now),
        end: end.unwrap_or(now),
        turns,
    })
}

/// Write a Claude session note to `Sessions/<YYYY>/<MM>/<stem>.md`. Returns the note path.
pub fn write_claude_note(vault: &Path, session: &ClaudeSession) -> std::io::Result<PathBuf> {
    let dir = sessions_dir(vault, &session.start);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.md", claude_note_stem(session)));
    write_atomic(&path, &render_claude_note(session))?;
    Ok(path)
}

/// Result of a sync run, returned to the frontend.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStats {
    pub scanned: usize,
    pub written: usize,
}

/// Top-level session transcripts under `<claude_dir>/<project>/<uuid>.jsonl`.
/// Skips nested `subagents/` dirs by only reading files directly in each project dir.
fn discover_transcripts(claude_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(projects) = std::fs::read_dir(claude_dir) {
        for proj in projects.flatten() {
            if !proj.path().is_dir() {
                continue;
            }
            if let Ok(files) = std::fs::read_dir(proj.path()) {
                for f in files.flatten() {
                    let p = f.path();
                    if p.is_file() && p.extension().is_some_and(|x| x == "jsonl") {
                        out.push(p);
                    }
                }
            }
        }
    }
    out
}

fn mtime_secs(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_state(path: &Path) -> HashMap<String, u64> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(path: &Path, state: &HashMap<String, u64>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string(state) {
        let _ = std::fs::write(path, s);
    }
}

/// Ingest all changed/new Claude transcripts under `claude_dir` into the vault. Uses a
/// `file → mtime` state file to skip unchanged transcripts. Non-fatal per file: an
/// unreadable/unparseable transcript is skipped (and recorded so it isn't retried).
pub fn sync_claude_sessions(
    claude_dir: &Path,
    vault: &Path,
    state_path: &Path,
) -> std::io::Result<SyncStats> {
    let mut state = load_state(state_path);
    let mut stats = SyncStats::default();
    for f in discover_transcripts(claude_dir) {
        stats.scanned += 1;
        let key = f.to_string_lossy().to_string();
        let mtime = mtime_secs(&f);
        if state.get(&key) == Some(&mtime) {
            continue;
        }
        match std::fs::read_to_string(&f) {
            Ok(content) => match parse_session(&content) {
                Some(session) => {
                    if write_claude_note(vault, &session).is_ok() {
                        stats.written += 1;
                        state.insert(key, mtime);
                    }
                }
                None => {
                    // No renderable turns — record so we don't reparse every run.
                    state.insert(key, mtime);
                }
            },
            Err(e) => log::warn!("claude sync: could not read {}: {e}", f.display()),
        }
    }
    save_state(state_path, &state);
    Ok(stats)
}

/// Frontend-invoked sync ("Sync Claude sessions now"). Resolves `~/.claude/projects`
/// and the sync-state file; the vault path comes from the caller.
#[tauri::command]
pub async fn sync_claude_sessions_cmd(
    app: tauri::AppHandle,
    vault_path: String,
) -> std::result::Result<SyncStats, String> {
    use tauri::Manager;
    if vault_path.trim().is_empty() {
        return Err("No vault path configured".into());
    }
    let claude_dir = app
        .path()
        .home_dir()
        .map_err(|e| e.to_string())?
        .join(".claude")
        .join("projects");
    let state_path = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("session-logs")
        .join("claude-sync-state.json");
    let vault = PathBuf::from(&vault_path);
    tokio::task::spawn_blocking(move || sync_claude_sessions(&claude_dir, &vault, &state_path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Startup sync: reads `logging.ingestClaude` + `logging.vaultPath` from settings.json and,
/// if enabled, ingests transcripts on a background thread so boot isn't blocked.
pub fn sync_on_startup(app: &tauri::AppHandle) {
    use tauri::Manager;
    let data_dir = match app.path().app_data_dir() {
        Ok(d) => d,
        Err(_) => return,
    };
    let content = match std::fs::read_to_string(data_dir.join("settings.json")) {
        Ok(c) => c,
        Err(_) => return,
    };
    let v: Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return,
    };
    let logging = v.get("logging");
    let ingest = logging
        .and_then(|l| l.get("ingestClaude"))
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let vault_path = logging
        .and_then(|l| l.get("vaultPath"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    if !ingest || vault_path.is_empty() {
        return;
    }
    let claude_dir = match app.path().home_dir() {
        Ok(h) => h.join(".claude").join("projects"),
        Err(_) => return,
    };
    let state_path = data_dir.join("session-logs").join("claude-sync-state.json");
    std::thread::spawn(move || {
        if let Err(e) = sync_claude_sessions(&claude_dir, &PathBuf::from(vault_path), &state_path) {
            log::warn!("claude startup sync failed: {e}");
        }
    });
}

/// Filename stem (no extension) for a session note, e.g. `2026-06-25 abc123de`.
pub fn claude_note_stem(session: &ClaudeSession) -> String {
    let short: String = session.session_id.chars().take(8).collect();
    format!("{} {}", session.start.format("%Y-%m-%d"), short)
}

/// Render a Claude session as a markdown note: frontmatter + conversation.
pub fn render_claude_note(session: &ClaudeSession) -> String {
    let mut out = String::from("---\n");
    out.push_str("type: claude\n");
    if !session.project.is_empty() {
        out.push_str(&format!("project: {}\n", session.project));
    }
    if !session.cwd.is_empty() {
        out.push_str(&format!("cwd: {}\n", session.cwd));
    }
    out.push_str(&format!("sessionId: {}\n", session.session_id));
    if let Some(ref m) = session.model {
        out.push_str(&format!("model: {}\n", m));
    }
    if let Some(ref b) = session.git_branch {
        out.push_str(&format!("gitBranch: {}\n", b));
    }
    out.push_str("tags: [transcript]\n");
    out.push_str(&format!("start: {}\n", session.start.format("%Y-%m-%dT%H:%M:%S")));
    out.push_str(&format!("end: {}\n", session.end.format("%Y-%m-%dT%H:%M:%S")));
    out.push_str("---\n\n## Conversation\n\n");

    for turn in &session.turns {
        match turn {
            Turn::User(t) => out.push_str(&format!("### 🧑 User\n\n{}\n\n", t)),
            Turn::Assistant(t) => out.push_str(&format!("### 🤖 Claude\n\n{}\n\n", t)),
            Turn::Tool { name, summary } => {
                if summary.is_empty() {
                    out.push_str(&format!("> 🔧 {}\n\n", name));
                } else {
                    out.push_str(&format!("> 🔧 {}: {}\n\n", name, summary));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
{"type":"user","sessionId":"abc123def456","cwd":"C:\\apps\\SlimRdm","gitBranch":"main","timestamp":"2026-06-25T01:01:55.545Z","message":{"role":"user","content":"How do I run tests?"}}
{"type":"assistant","sessionId":"abc123def456","timestamp":"2026-06-25T01:02:07.868Z","message":{"model":"claude-opus-4-8","content":[{"type":"thinking","thinking":"secret internal"},{"type":"text","text":"Run cargo test."},{"type":"tool_use","name":"Bash","input":{"command":"cargo test --lib"}}]}}
{"type":"user","sessionId":"abc123def456","timestamp":"2026-06-25T01:02:10Z","message":{"content":[{"type":"tool_result","content":"ok"}]}}
{"type":"mode","mode":"x","sessionId":"abc123def456"}
{"isSidechain":true,"type":"assistant","timestamp":"2026-06-25T01:03:00Z","message":{"model":"x","content":[{"type":"text","text":"sidechain noise"}]}}
{"type":"assistant","sessionId":"abc123def456","timestamp":"2026-06-25T01:04:00Z","message":{"model":"<synthetic>","content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/main.rs"}}]}}
"#;

    #[test]
    fn parses_turns_in_order_skipping_noise() {
        let s = parse_session(FIXTURE).unwrap();
        assert_eq!(s.session_id, "abc123def456");
        assert_eq!(s.project, "SlimRdm");
        assert_eq!(s.git_branch.as_deref(), Some("main"));
        assert_eq!(s.model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(
            s.turns,
            vec![
                Turn::User("How do I run tests?".into()),
                Turn::Assistant("Run cargo test.".into()),
                Turn::Tool { name: "Bash".into(), summary: "cargo test --lib".into() },
                Turn::Tool { name: "Edit".into(), summary: "src/main.rs".into() },
            ]
        );
    }

    #[test]
    fn stem_uses_date_and_short_id() {
        let s = parse_session(FIXTURE).unwrap();
        // Derive expected from the session's own (local-converted) start so the
        // assertion is timezone-independent.
        let expected = format!("{} abc123de", s.start.format("%Y-%m-%d"));
        assert_eq!(claude_note_stem(&s), expected);
    }

    #[test]
    fn note_has_frontmatter_and_ordered_conversation() {
        let s = parse_session(FIXTURE).unwrap();
        let note = render_claude_note(&s);
        assert!(note.starts_with("---\n"));
        assert!(note.contains("type: claude"));
        assert!(note.contains("project: SlimRdm"));
        assert!(note.contains("cwd: C:\\apps\\SlimRdm"));
        assert!(note.contains("model: claude-opus-4-8"));
        assert!(note.contains("tags: [transcript]"));
        // Order: user prompt, then reply, then tool markers.
        let u = note.find("How do I run tests?").unwrap();
        let a = note.find("Run cargo test.").unwrap();
        let tool = note.find("> 🔧 Bash: cargo test --lib").unwrap();
        assert!(u < a && a < tool);
        assert!(note.contains("> 🔧 Edit: src/main.rs"));
        // Internal thinking must never leak into the note.
        assert!(!note.contains("secret internal"));
    }

    #[test]
    fn writes_note_to_dated_sessions_folder() {
        let s = parse_session(FIXTURE).unwrap();
        let vault = std::env::temp_dir().join(format!("slimrdm-test-{}", uuid::Uuid::new_v4()));
        let p = write_claude_note(&vault, &s).unwrap();
        let expected = format!("Sessions/{}/{}.md", s.start.format("%Y/%m"), claude_note_stem(&s));
        assert!(p.ends_with(&expected), "{p:?} should end with {expected}");
        assert!(std::fs::read_to_string(&p).unwrap().contains("How do I run tests?"));
        // Daily notes belong to Cosmos now; ingest must not create one.
        assert!(!vault.join("Daily").exists());
        std::fs::remove_dir_all(&vault).ok();
    }

    #[test]
    fn project_is_the_folder_under_apps_and_empty_for_home_or_root() {
        assert_eq!(project_from_cwd("C:\\Apps\\NLM\\lab"), "NLM");
        assert_eq!(project_from_cwd("c:/apps/Sleepy"), "Sleepy");
        assert_eq!(project_from_cwd("C:\\apps"), "");
        assert_eq!(project_from_cwd("C:\\Users\\KingKarl"), "");
        assert_eq!(project_from_cwd("C:\\Users\\KingKarl\\Documents\\notes"), "notes");
        assert_eq!(project_from_cwd(""), "");
    }

    #[test]
    fn sync_writes_then_skips_unchanged_then_rerenders() {
        let base = std::env::temp_dir().join(format!("slimrdm-test-{}", uuid::Uuid::new_v4()));
        let claude = base.join("projects");
        let proj = claude.join("C--apps-Foo");
        std::fs::create_dir_all(&proj).unwrap();
        let f = proj.join("sess.jsonl");
        std::fs::write(&f, FIXTURE).unwrap();
        let vault = base.join("vault");
        let state = base.join("session-logs/claude-sync-state.json");

        let s1 = sync_claude_sessions(&claude, &vault, &state).unwrap();
        assert_eq!((s1.scanned, s1.written), (1, 1));

        // Unchanged mtime → nothing re-written.
        let s2 = sync_claude_sessions(&claude, &vault, &state).unwrap();
        assert_eq!((s2.scanned, s2.written), (1, 0));

        // Touch (new mtime) → re-rendered.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(&f, FIXTURE).unwrap();
        let s3 = sync_claude_sessions(&claude, &vault, &state).unwrap();
        assert_eq!(s3.written, 1);

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn empty_transcript_is_none() {
        assert!(parse_session("").is_none());
        assert!(parse_session(r#"{"type":"mode","mode":"x"}"#).is_none());
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let s = parse_session("not json\n{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}").unwrap();
        assert_eq!(s.turns, vec![Turn::User("hi".into())]);
    }
}
