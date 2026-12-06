//! The launcher's log files under `%LOCALAPPDATA%\lvinux\logs` (or
//! `LVINUX_HOME\logs`): a name per start, the ten newest kept.
//!
//! The name changed on 2026-11-27 (`play-<date>-<pid>.log` before,
//! `lvinux-nvidia-play-<date>-<pid>.log` after). A name sort cannot order the
//! two side by side — `'l' < 'p'`, so every old file sorts after every new one
//! — and the old `rev().skip(9)` therefore kept the old files and deleted the
//! new. The files are ordered by modification time instead.

use std::path::{Path, PathBuf};

/// The start of the built-in launcher's log names (`scripts\play-foxhound.ps1`'s
/// are `lvinux-nvidia-<date>-<time>.log`, kept apart from these).
pub(crate) const PREFIX: &str = "lvinux-nvidia-play-";

/// A new log file's name under `logs`, after all but the nine newest of ours
/// are removed (with the new file, ten are kept). The process id is part of the
/// name: two starts in one second had the same name once (2026-11-26), and one
/// of them was left without a log.
pub(crate) fn new_file(logs: &Path, stamp: &str, process: u32) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(logs)?;
    prune(logs);
    Ok(logs.join(format!("{PREFIX}{stamp}-{process}.log")))
}

fn ours(name: &str) -> bool {
    name.starts_with(PREFIX) || name.starts_with("play-")
}

/// Removes all but the nine newest of our logs (the caller writes the tenth).
fn prune(logs: &Path) {
    let mut old: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| ours(&entry.file_name().to_string_lossy()))
        .map(|entry| {
            let time = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (time, entry.path())
        })
        .collect();
    old.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, gone) in old.iter().rev().skip(9) {
        let _ = std::fs::remove_file(gone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_time(path: &Path, seconds: u64) {
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(time))
            .unwrap();
    }

    /// The two naming schemes overlap without ordering, so the oldest files
    /// must go even when their names would sort last.
    #[test]
    fn the_newest_logs_survive_whatever_their_names() {
        let dir = std::env::temp_dir().join(format!("lvinux-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The old names are the oldest files, so they are the first to go.
        let old = ["play-20261101-000000-1.log".to_owned(), "play-20261102-000000-2.log".to_owned()];
        let newer: Vec<String> = (0..12)
            .map(|i| format!("lvinux-nvidia-play-202612{:02}-000000-{i}.log", i + 1))
            .collect();
        for (i, name) in old.iter().chain(newer.iter()).enumerate() {
            let path = dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            set_time(&path, 1_000 + i as u64 * 60);
        }
        let new = new_file(&dir, "20261206-000000", 42).unwrap();
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| ours(name))
            .collect();
        assert_eq!(left.len(), 9, "{left:?}");
        for name in &old {
            assert!(!dir.join(name).exists(), "the oldest log was kept: {name}");
        }
        // Five were removed: the two old names and the first three of the newer.
        assert!(!dir.join(&newer[0]).exists() && !dir.join(&newer[2]).exists());
        assert!(dir.join(&newer[11]).exists());
        std::fs::write(&new, b"x").unwrap();
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().flatten().filter(|e| ours(&e.file_name().to_string_lossy())).count(),
            10
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
