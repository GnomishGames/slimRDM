//! Crash-safe storage for restoring sessions after a restart.
//!
//! `session-restore/layout.json` describes the open tabs and panes; its contents are
//! opaque here and owned by `src/utils/sessionSnapshot.ts`. Each terminal's scrollback
//! sits beside it as `<session id>.scrollback`, redacted before it reaches disk.

use lazy_static::lazy_static;
use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::commands::logging::redact;

const LAYOUT_FILE: &str = "layout.json";
const SCROLLBACK_EXT: &str = "scrollback";

type CmdResult<T> = std::result::Result<T, String>;

lazy_static! {
    /// Serializes file access: concurrent saves of one file share a temp path.
    static ref IO_LOCK: Mutex<()> = Mutex::new(());
    /// Passwords used this run, masked wherever the remote echoed them.
    static ref SECRETS: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Mask `secret` in any scrollback saved from now on.
pub fn register_secret(secret: &str) {
    if !secret.is_empty() {
        lock(&SECRETS).insert(secret.to_string());
    }
}

/// Unlike `logging::write_atomic`, syncs before the rename: without that a power
/// cut can persist the rename but not the data, leaving an empty file.
fn write_durable(path: &Path, body: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

fn read_optional(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Session ids become file names, so anything that could leave the directory is refused.
fn scrollback_path(dir: &Path, session_id: &str) -> std::io::Result<PathBuf> {
    let safe = !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !safe {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid session id",
        ));
    }
    Ok(dir.join(format!("{session_id}.{SCROLLBACK_EXT}")))
}

/// Write the layout, then drop scrollback of sessions it no longer mentions.
fn save_layout(dir: &Path, layout: &str, session_ids: &[String]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    write_durable(&dir.join(LAYOUT_FILE), layout)?;
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let stale = path.extension().is_some_and(|x| x == SCROLLBACK_EXT)
            && !path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| session_ids.iter().any(|id| id == stem));
        if stale {
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
}

fn save_scrollback(
    dir: &Path,
    session_id: &str,
    text: &str,
    secrets: &[String],
    patterns: &[String],
) -> std::io::Result<()> {
    let path = scrollback_path(dir, session_id)?;
    std::fs::create_dir_all(dir)?;
    write_durable(&path, &redact(text, secrets, patterns))
}

fn clear(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Run `f` on the restore directory off the main thread, holding the IO lock.
async fn with_dir<T: Send + 'static>(
    app: tauri::AppHandle,
    f: impl FnOnce(&Path) -> std::io::Result<T> + Send + 'static,
) -> CmdResult<T> {
    use tauri::Manager;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("session-restore");
    tokio::task::spawn_blocking(move || {
        let _guard = lock(&IO_LOCK);
        f(&dir)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn session_restore_load(app: tauri::AppHandle) -> CmdResult<Option<String>> {
    with_dir(app, |dir| read_optional(&dir.join(LAYOUT_FILE))).await
}

#[tauri::command]
pub async fn session_restore_save(
    app: tauri::AppHandle,
    layout: String,
    session_ids: Vec<String>,
) -> CmdResult<()> {
    with_dir(app, move |dir| save_layout(dir, &layout, &session_ids)).await
}

#[tauri::command]
pub async fn session_restore_load_scrollback(
    app: tauri::AppHandle,
    session_id: String,
) -> CmdResult<Option<String>> {
    with_dir(app, move |dir| read_optional(&scrollback_path(dir, &session_id)?)).await
}

#[tauri::command]
pub async fn session_restore_save_scrollback(
    app: tauri::AppHandle,
    session_id: String,
    text: String,
    redaction_patterns: Vec<String>,
) -> CmdResult<()> {
    let secrets: Vec<String> = lock(&SECRETS).iter().cloned().collect();
    with_dir(app, move |dir| {
        save_scrollback(dir, &session_id, &text, &secrets, &redaction_patterns)
    })
    .await
}

#[tauri::command]
pub async fn session_restore_clear(app: tauri::AppHandle) -> CmdResult<()> {
    with_dir(app, clear).await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            TempDir(std::env::temp_dir().join(format!("slimrdm-restore-{}", uuid::Uuid::new_v4())))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scrollback(dir: &Path, id: &str) -> Option<String> {
        read_optional(&scrollback_path(dir, id).unwrap()).unwrap()
    }

    #[test]
    fn layout_replaces_the_previous_one_and_leaves_no_temp_file() {
        let t = TempDir::new();
        save_layout(&t.0, "one", &[]).unwrap();
        save_layout(&t.0, "two", &[]).unwrap();
        assert_eq!(read_optional(&t.0.join(LAYOUT_FILE)).unwrap().as_deref(), Some("two"));
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), 1);
    }

    #[test]
    fn saving_the_layout_prunes_only_unreferenced_scrollback() {
        let t = TempDir::new();
        save_scrollback(&t.0, "keep-1", "a", &[], &[]).unwrap();
        save_scrollback(&t.0, "drop-1", "b", &[], &[]).unwrap();
        save_layout(&t.0, "{}", &["keep-1".to_string()]).unwrap();
        assert_eq!(scrollback(&t.0, "keep-1").as_deref(), Some("a"));
        assert_eq!(scrollback(&t.0, "drop-1"), None);
    }

    #[test]
    fn scrollback_is_redacted_but_keeps_its_escapes() {
        let t = TempDir::new();
        save_scrollback(
            &t.0,
            "s",
            "\x1b[32mlogin hunter2\x1b[0m\r\ntoken=abc\r\nticket-42",
            &["hunter2".to_string()],
            &["ticket-\\d+".to_string()],
        )
        .unwrap();
        assert_eq!(
            scrollback(&t.0, "s").as_deref(),
            Some("\x1b[32mlogin ████\x1b[0m\r\ntoken=████\r\n████")
        );
    }

    #[test]
    fn session_ids_cannot_escape_the_directory() {
        let dir = Path::new("base");
        for id in ["", "../x", "a/b", "a\\b", "C:x", "a.b"] {
            assert!(scrollback_path(dir, id).is_err(), "{id:?} accepted");
        }
    }

    #[test]
    fn clear_removes_everything_and_tolerates_a_missing_dir() {
        let t = TempDir::new();
        clear(&t.0).unwrap();
        save_scrollback(&t.0, "s", "a", &[], &[]).unwrap();
        clear(&t.0).unwrap();
        assert!(!t.0.exists());
    }
}
