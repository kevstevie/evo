use crate::error::{RalphError, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Marker that delimits the harness-managed block inside `workspace/CLAUDE.md`.
/// Anything outside these markers is preserved verbatim, so the user (or a
/// project starter) can keep their own CLAUDE.md content untouched.
const LESSONS_BEGIN: &str = "<!-- BEGIN ralphlike-lessons -->";
const LESSONS_END: &str = "<!-- END ralphlike-lessons -->";

/// Cap entries-per-stage rendered into CLAUDE.md. Keeps the file readable
/// even if a stage thrashes for many attempts.
const LESSONS_PER_STAGE: usize = 10;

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

/// Rebuild the harness-managed block in `workspace/CLAUDE.md` from the
/// on-disk ledgers for `stage_ids` (in pipeline order). Idempotent: if the
/// markers already exist, the block between them is replaced; otherwise
/// the block is appended. Any content outside the markers is left intact.
///
/// Called after every failure so claude — which auto-loads CLAUDE.md from
/// the working dir — sees the running list of mistakes across all stages
/// in this run, not just the per-stage retry context.
pub fn rewrite_workspace_lessons(
    workspace: &Path,
    run_dir: &Path,
    stage_ids: &[&str],
) -> Result<()> {
    let mut sections = String::new();
    let mut any = false;
    for stage_id in stage_ids {
        let entries = read_recent(run_dir, stage_id, LESSONS_PER_STAGE)?;
        if entries.is_empty() {
            continue;
        }
        any = true;
        sections.push_str(&format!("### {stage_id}\n"));
        for e in &entries {
            sections.push_str(&format!("- attempt {}: {}\n", e.attempt, e.reason));
        }
        sections.push('\n');
    }
    if !any {
        return Ok(());
    }

    let block = format!(
        "{LESSONS_BEGIN}\n## Lessons learned (auto-recorded by ralphlike)\n\n\
         These are gate failures from prior attempts in this run. Do not repeat them.\n\n\
         {sections}{LESSONS_END}\n"
    );

    let path = workspace.join("CLAUDE.md");
    let existing = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(RalphError::io(&path, e)),
    };

    let new_contents = splice_block(&existing, &block);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| RalphError::io(parent, e))?;
    }
    fs::write(&path, new_contents).map_err(|e| RalphError::io(&path, e))
}

/// If both markers exist, replace the span (inclusive) with `block`.
/// Otherwise append `block` to the end, separated by a blank line.
fn splice_block(existing: &str, block: &str) -> String {
    if let (Some(begin), Some(end_start)) = (existing.find(LESSONS_BEGIN), existing.find(LESSONS_END)) {
        if end_start > begin {
            let end = end_start + LESSONS_END.len();
            // Consume one trailing newline after END so we don't double up
            // on blank lines on each rewrite.
            let tail_start = if existing.as_bytes().get(end) == Some(&b'\n') {
                end + 1
            } else {
                end
            };
            let mut out = String::with_capacity(existing.len() + block.len());
            out.push_str(&existing[..begin]);
            out.push_str(block);
            out.push_str(&existing[tail_start..]);
            return out;
        }
    }
    let mut out = String::with_capacity(existing.len() + block.len() + 2);
    out.push_str(existing);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(block);
    out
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

    #[test]
    fn rewrite_creates_claude_md_when_missing() {
        let run_dir = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        append(run_dir.path(), "plan", &entry(1, "no tasks found")).unwrap();

        rewrite_workspace_lessons(workspace.path(), run_dir.path(), &["plan", "test"]).unwrap();

        let body = fs::read_to_string(workspace.path().join("CLAUDE.md")).unwrap();
        assert!(body.contains(LESSONS_BEGIN));
        assert!(body.contains(LESSONS_END));
        assert!(body.contains("### plan"));
        assert!(body.contains("attempt 1: no tasks found"));
        // No `test` section because that ledger is empty.
        assert!(!body.contains("### test"));
    }

    #[test]
    fn rewrite_preserves_user_content_outside_markers() {
        let run_dir = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let path = workspace.path().join("CLAUDE.md");
        fs::write(&path, "# Project\n\nUser-authored content.\n").unwrap();
        append(run_dir.path(), "plan", &entry(1, "fail-1")).unwrap();

        rewrite_workspace_lessons(workspace.path(), run_dir.path(), &["plan"]).unwrap();
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.starts_with("# Project\n\nUser-authored content.\n"));
        assert!(body.contains("attempt 1: fail-1"));
    }

    #[test]
    fn rewrite_replaces_existing_block_in_place() {
        let run_dir = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        append(run_dir.path(), "plan", &entry(1, "first")).unwrap();
        rewrite_workspace_lessons(workspace.path(), run_dir.path(), &["plan"]).unwrap();

        // Second failure → ledger has 2 entries; rewrite must not duplicate the block.
        append(run_dir.path(), "plan", &entry(2, "second")).unwrap();
        rewrite_workspace_lessons(workspace.path(), run_dir.path(), &["plan"]).unwrap();

        let body = fs::read_to_string(workspace.path().join("CLAUDE.md")).unwrap();
        assert_eq!(body.matches(LESSONS_BEGIN).count(), 1);
        assert_eq!(body.matches(LESSONS_END).count(), 1);
        assert!(body.contains("attempt 1: first"));
        assert!(body.contains("attempt 2: second"));
    }

    #[test]
    fn rewrite_is_noop_when_no_failures_recorded() {
        let run_dir = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        rewrite_workspace_lessons(workspace.path(), run_dir.path(), &["plan", "test"]).unwrap();
        // No CLAUDE.md created.
        assert!(!workspace.path().join("CLAUDE.md").exists());
    }
}
