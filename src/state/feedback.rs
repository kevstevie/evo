use crate::error::{RalphError, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// One failure record for a stage attempt. Persisted as one JSON object per
/// line in `runs/<id>/feedback/<stage>.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackEntry {
    pub attempt: u32,
    pub reason: String,
    pub at: DateTime<Utc>,
}

pub fn ledger_path(run_dir: &Path, stage_id: &str) -> PathBuf {
    run_dir.join("feedback").join(format!("{stage_id}.jsonl"))
}

/// Append a failure entry. Creates the `feedback/` dir on first call. The
/// ledger is never truncated — prior failures stay across rollbacks so the
/// model can see the full pattern when re-entering a stage.
pub fn append(run_dir: &Path, stage_id: &str, entry: &FeedbackEntry) -> Result<()> {
    let path = ledger_path(run_dir, stage_id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| RalphError::io(parent, e))?;
    }
    let line = serde_json::to_string(entry).map_err(|e| RalphError::json(&path, e))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| RalphError::io(&path, e))?;
    writeln!(file, "{line}").map_err(|e| RalphError::io(&path, e))?;
    Ok(())
}

/// Return up to `limit` most recent entries, oldest first within the slice.
/// Returns an empty vec if the ledger does not exist.
pub fn read_recent(run_dir: &Path, stage_id: &str, limit: usize) -> Result<Vec<FeedbackEntry>> {
    let path = ledger_path(run_dir, stage_id);
    let file = match fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(RalphError::io(&path, e)),
    };
    let mut entries = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| RalphError::io(&path, e))?;
        if line.trim().is_empty() {
            continue;
        }
        let entry: FeedbackEntry =
            serde_json::from_str(&line).map_err(|e| RalphError::json(&path, e))?;
        entries.push(entry);
    }
    if entries.len() > limit {
        let drop = entries.len() - limit;
        entries.drain(0..drop);
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn entry(attempt: u32, reason: &str) -> FeedbackEntry {
        FeedbackEntry {
            attempt,
            reason: reason.into(),
            at: Utc::now(),
        }
    }

    #[test]
    fn read_returns_empty_when_ledger_missing() {
        let tmp = TempDir::new().unwrap();
        let got = read_recent(tmp.path(), "plan", 5).unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn append_then_read_roundtrips_entries_in_order() {
        let tmp = TempDir::new().unwrap();
        append(tmp.path(), "plan", &entry(1, "no tasks found")).unwrap();
        append(tmp.path(), "plan", &entry(2, "format invalid")).unwrap();

        let got = read_recent(tmp.path(), "plan", 5).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].attempt, 1);
        assert_eq!(got[0].reason, "no tasks found");
        assert_eq!(got[1].attempt, 2);
    }

    #[test]
    fn read_recent_caps_to_limit_dropping_oldest() {
        let tmp = TempDir::new().unwrap();
        for i in 1..=7 {
            append(tmp.path(), "test", &entry(i, &format!("failure {i}"))).unwrap();
        }
        let got = read_recent(tmp.path(), "test", 3).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].attempt, 5);
        assert_eq!(got[2].attempt, 7);
    }

    #[test]
    fn ledger_is_per_stage() {
        let tmp = TempDir::new().unwrap();
        append(tmp.path(), "plan", &entry(1, "p1")).unwrap();
        append(tmp.path(), "test", &entry(1, "t1")).unwrap();
        let plan = read_recent(tmp.path(), "plan", 5).unwrap();
        let test = read_recent(tmp.path(), "test", 5).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(test.len(), 1);
        assert_eq!(plan[0].reason, "p1");
        assert_eq!(test[0].reason, "t1");
    }
}
