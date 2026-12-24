//! Which Claude Code conversation each local terminal is running, so a restart can resume it.
//!
//! Every interactive `claude` process keeps `~/.claude/sessions/<pid>.json` while it
//! runs. That file is internal to Claude Code: anything unreadable is treated as "no
//! conversation" and the tab simply reopens as a plain shell.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::commands::trm::{shells, Shell};

type CmdResult<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClaudeConversation {
    pub id: String,
    pub cwd: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    pid: u32,
    session_id: String,
    cwd: String,
    started_at: u64,
    #[serde(default)]
    kind: Option<String>,
}

fn read_records(dir: &Path) -> Vec<Record> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| serde_json::from_str::<Record>(&std::fs::read_to_string(p).ok()?).ok())
        .filter(|r| r.kind.as_deref().is_none_or(|k| k == "interactive"))
        .collect()
}

/// Number of parent links from `pid` up to `ancestor`, if it is one.
fn depth_below(pid: u32, ancestor: u32, parents: &HashMap<u32, u32>) -> Option<usize> {
    let mut current = pid;
    // Bounded because recycled pids can make the parent links loop.
    for depth in 1..=32 {
        current = *parents.get(&current)?;
        if current == ancestor {
            return Some(depth);
        }
    }
    None
}

/// The conversation nearest the shell: a Claude started by Claude is not the pane's own.
/// Records older than the shell are leftovers from a crash whose pid has been reused.
fn conversation_in(
    shell: &Shell,
    records: &[Record],
    parents: &HashMap<u32, u32>,
) -> Option<ClaudeConversation> {
    records
        .iter()
        .filter(|r| r.started_at >= shell.started_at)
        .filter_map(|r| Some((depth_below(r.pid, shell.pid, parents)?, r)))
        .min_by_key(|(depth, r)| (*depth, std::cmp::Reverse(r.started_at)))
        .map(|(_, r)| ClaudeConversation {
            id: r.session_id.clone(),
            cwd: r.cwd.clone(),
        })
}

/// Parent pid of every running process.
#[cfg(windows)]
fn process_parents() -> std::io::Result<HashMap<u32, u32>> {
    use std::ffi::c_void;

    #[repr(C)]
    struct ProcessEntry32W {
        size: u32,
        usage: u32,
        pid: u32,
        default_heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_pid: u32,
        base_priority: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const TH32CS_SNAPPROCESS: u32 = 2;
    const INVALID_HANDLE: isize = -1;

    let mut parents = HashMap::new();
    // SAFETY: the entry is a correctly sized PROCESSENTRY32W that outlives the calls,
    // and the handle is checked before use and closed exactly once.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot as isize == INVALID_HANDLE {
            return Err(std::io::Error::last_os_error());
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            parents.insert(entry.pid, entry.parent_pid);
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    Ok(parents)
}

/// Parent pid of every running process.
#[cfg(not(windows))]
fn process_parents() -> std::io::Result<HashMap<u32, u32>> {
    let out = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid="])
        .output()?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            Some((cols.next()?.parse().ok()?, cols.next()?.parse().ok()?))
        })
        .collect())
}

fn claude_dir(app: &tauri::AppHandle) -> CmdResult<PathBuf> {
    use tauri::Manager;
    Ok(app.path().home_dir().map_err(|e| e.to_string())?.join(".claude"))
}

/// Every running local terminal, with its conversation or `None`.
#[tauri::command]
pub async fn trm_claude_conversations(
    app: tauri::AppHandle,
) -> CmdResult<HashMap<String, Option<ClaudeConversation>>> {
    let dir = claude_dir(&app)?.join("sessions");
    tokio::task::spawn_blocking(move || {
        let shells = shells();
        let records = read_records(&dir);
        let parents = if shells.is_empty() || records.is_empty() {
            HashMap::new()
        } else {
            process_parents()?
        };
        Ok(shells
            .into_iter()
            .map(|(id, shell)| {
                let conversation = conversation_in(&shell, &records, &parents);
                (id, conversation)
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e: std::io::Error| e.to_string())
}

/// Claude only writes a transcript once something has been said; without one,
/// `claude --resume` fails.
fn has_transcript(projects: &Path, id: &str) -> bool {
    if uuid::Uuid::parse_str(id).is_err() {
        return false;
    }
    let file = format!("{id}.jsonl");
    std::fs::read_dir(projects)
        .is_ok_and(|dirs| dirs.flatten().any(|d| d.path().join(&file).is_file()))
}

#[tauri::command]
pub async fn claude_conversation_exists(app: tauri::AppHandle, id: String) -> CmdResult<bool> {
    let projects = claude_dir(&app)?.join("projects");
    tokio::task::spawn_blocking(move || has_transcript(&projects, &id))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(pid: u32, id: &str, started_at: u64) -> Record {
        Record {
            pid,
            session_id: id.into(),
            cwd: "C:\\apps".into(),
            started_at,
            kind: None,
        }
    }

    const SHELL: Shell = Shell { pid: 10, started_at: 1_000 };

    fn found(records: &[Record], parents: &[(u32, u32)]) -> Option<String> {
        conversation_in(&SHELL, records, &parents.iter().copied().collect()).map(|c| c.id)
    }

    #[test]
    fn finds_claude_below_the_shell_even_through_a_wrapper() {
        let parents = [(10, 1), (11, 10), (12, 11)];
        assert_eq!(found(&[record(12, "a", 2_000)], &parents).as_deref(), Some("a"));
    }

    #[test]
    fn prefers_the_outer_claude_over_one_it_started() {
        let parents = [(11, 10), (12, 11)];
        let records = [record(12, "inner", 3_000), record(11, "outer", 2_000)];
        assert_eq!(found(&records, &parents).as_deref(), Some("outer"));
    }

    #[test]
    fn ignores_other_panes_leftover_records_and_pid_loops() {
        assert_eq!(found(&[record(21, "other", 2_000)], &[(21, 20), (20, 1)]), None);
        assert_eq!(found(&[record(11, "stale", 999)], &[(11, 10)]), None);
        assert_eq!(found(&[record(30, "loop", 2_000)], &[(30, 31), (31, 30)]), None);
    }

    #[test]
    fn this_process_has_its_real_parent() {
        let parents = process_parents().unwrap();
        assert!(parents.contains_key(&std::process::id()));
        #[cfg(unix)]
        assert_eq!(parents[&std::process::id()], std::os::unix::process::parent_id());
    }

    #[test]
    fn a_child_process_is_found_below_us() {
        #[cfg(windows)]
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let depth = depth_below(child.id(), std::process::id(), &process_parents().unwrap());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(depth, Some(1));
    }

    #[test]
    fn reads_only_interactive_records_and_real_transcripts() {
        let dir = std::env::temp_dir().join(format!("slimrdm-claude-{}", uuid::Uuid::new_v4()));
        let id = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(dir.join("proj")).unwrap();
        let json = |kind: &str| {
            format!(r#"{{"pid":5,"sessionId":"{id}","cwd":"x","startedAt":7,"kind":"{kind}","new":1}}"#)
        };
        std::fs::write(dir.join("5.json"), json("interactive")).unwrap();
        std::fs::write(dir.join("6.json"), json("bg")).unwrap();
        std::fs::write(dir.join("7.json"), "{half").unwrap();
        std::fs::write(dir.join("5.abc.key"), "{}").unwrap();
        std::fs::write(dir.join("proj").join(format!("{id}.jsonl")), "").unwrap();
        let records = read_records(&dir);
        let exists = has_transcript(&dir, &id);
        let missing = has_transcript(&dir, &uuid::Uuid::new_v4().to_string());
        let unsafe_id = has_transcript(&dir, "../x");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(records.len(), 1);
        assert!(exists && !missing && !unsafe_id);
    }
}
