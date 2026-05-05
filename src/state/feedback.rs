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

/// Snapshot of a path mentioned in a gate's failure reason. Captures whether
/// the path is missing/file/dir/symlink and — critically — what's actually
/// behind a symlink, so the model can spot when the gate's diagnostic
/// disagrees with reality (e.g. `find` not following a symlink).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathSnapshot {
    pub path: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<String>,
    /// Recursive file count when descending the path (start-point symlink
    /// followed). Set for `dir` and `symlink`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct FailureContext {
    pub paths: Vec<PathSnapshot>,
}

/// One failure record for a stage attempt. Persisted as one JSON object per
/// line in `runs/<id>/feedback/<stage>.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackEntry {
    pub attempt: u32,
    pub reason: String,
    pub at: DateTime<Utc>,
    /// Filesystem snapshot for paths referenced in `reason`. Old ledger
    /// entries (written before this field existed) deserialize with `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<FailureContext>,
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

/// Extract path-like tokens from a gate failure reason and snapshot each
/// against the workspace. Returns `None` if no path-like tokens are found
/// or none resolve to anything notable. Capped at `MAX_DIAGNOSED_PATHS`
/// to keep ledger entries small.
const MAX_DIAGNOSED_PATHS: usize = 3;

pub fn diagnose_failure(workspace: &Path, reason: &str) -> Option<FailureContext> {
    let candidates = extract_path_tokens(reason);
    let mut paths = Vec::new();
    let mut seen = Vec::new();
    for cand in candidates {
        if seen.iter().any(|s| s == &cand) {
            continue;
        }
        seen.push(cand.clone());
        if let Some(snap) = snapshot_path(workspace, &cand) {
            paths.push(snap);
            if paths.len() >= MAX_DIAGNOSED_PATHS {
                break;
            }
        }
    }
    if paths.is_empty() {
        None
    } else {
        Some(FailureContext { paths })
    }
}

/// Heuristic path extractor: tokens containing `/` or ending in a short
/// alphabetic extension. Punctuation is trimmed from the edges so that
/// `'tests/'` and `test_plan.md.` both produce clean tokens.
fn extract_path_tokens(reason: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in reason.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| {
            !c.is_alphanumeric() && c != '/' && c != '.' && c != '_' && c != '-'
        });
        if trimmed.is_empty() || trimmed.contains("://") {
            continue;
        }
        if trimmed.contains('/') || has_short_alpha_extension(trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn has_short_alpha_extension(s: &str) -> bool {
    let Some(idx) = s.rfind('.') else {
        return false;
    };
    let ext = &s[idx + 1..];
    !ext.is_empty()
        && ext.len() <= 5
        && ext.chars().all(|c| c.is_ascii_alphabetic())
        && idx > 0
}

fn snapshot_path(workspace: &Path, rel: &str) -> Option<PathSnapshot> {
    let cleaned = rel.trim_end_matches('/');
    let abs = workspace.join(cleaned);
    let lmeta = match fs::symlink_metadata(&abs) {
        Ok(m) => m,
        Err(_) => {
            return Some(PathSnapshot {
                path: cleaned.to_string(),
                kind: "missing".into(),
                symlink_target: None,
                file_count: None,
            });
        }
    };
    if lmeta.file_type().is_symlink() {
        let target = fs::read_link(&abs)
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let count = count_files_recursive(&abs).ok();
        return Some(PathSnapshot {
            path: cleaned.to_string(),
            kind: "symlink".into(),
            symlink_target: target,
            file_count: count,
        });
    }
    if lmeta.is_dir() {
        let count = count_files_recursive(&abs).ok();
        return Some(PathSnapshot {
            path: cleaned.to_string(),
            kind: "dir".into(),
            symlink_target: None,
            file_count: count,
        });
    }
    if lmeta.is_file() {
        return Some(PathSnapshot {
            path: cleaned.to_string(),
            kind: "file".into(),
            symlink_target: None,
            file_count: None,
        });
    }
    Some(PathSnapshot {
        path: cleaned.to_string(),
        kind: "other".into(),
        symlink_target: None,
        file_count: None,
    })
}

/// Recursive file count, capped to keep IO bounded on very large trees.
/// Follows the start-point symlink (`fs::read_dir` opens by path, so a
/// dir-symlink is descended into) but does not chase symlinks inside.
fn count_files_recursive(root: &Path) -> std::io::Result<usize> {
    const CAP: usize = 500;
    let mut count = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let read = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for entry in read.flatten() {
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                count += 1;
                if count >= CAP {
                    return Ok(count);
                }
            }
        }
    }
    Ok(count)
}

/// Render a snapshot as a single inline line for prompt/CLAUDE.md output.
fn render_snapshot(s: &PathSnapshot) -> String {
    match s.kind.as_str() {
        "symlink" => {
            let target = s.symlink_target.as_deref().unwrap_or("?");
            match s.file_count {
                Some(n) => format!("{}: symlink → {} ({n} file(s) inside)", s.path, target),
                None => format!("{}: symlink → {}", s.path, target),
            }
        }
        "dir" => match s.file_count {
            Some(n) => format!("{}: dir ({n} file(s) inside)", s.path),
            None => format!("{}: dir", s.path),
        },
        "file" => format!("{}: file", s.path),
        "missing" => format!("{}: missing", s.path),
        other => format!("{}: {other}", s.path),
    }
}

/// Normalize a gate failure reason into a stable signature for repetition
/// detection. Numbers are masked, whitespace collapsed, lowercase.
/// Two failures share a signature iff they share the underlying error class.
pub fn signature(reason: &str) -> String {
    let mut out = String::with_capacity(reason.len());
    let mut in_digits = false;
    for c in reason.chars().take(200) {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('N');
                in_digits = true;
            }
            continue;
        }
        in_digits = false;
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out.trim().to_string()
}

/// True iff the last `k` ledger entries (chronological) all share the same
/// signature. Used to halt the run when retries clearly aren't producing
/// new information — typically a gate misdiagnosis or environmental issue
/// the model can't fix on its own.
pub fn last_k_share_signature(run_dir: &Path, stage_id: &str, k: usize) -> Result<bool> {
    if k < 2 {
        return Ok(false);
    }
    let entries = read_recent(run_dir, stage_id, k)?;
    if entries.len() < k {
        return Ok(false);
    }
    let first = signature(&entries[0].reason);
    Ok(entries.iter().skip(1).all(|e| signature(&e.reason) == first))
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
            if let Some(ctx) = &e.context {
                for snap in &ctx.paths {
                    sections.push_str(&format!("  └ {}\n", render_snapshot(snap)));
                }
            }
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
            context: None,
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

    // -- diagnose_failure ----------------------------------------------------

    #[test]
    fn diagnose_returns_none_when_no_path_tokens() {
        let workspace = TempDir::new().unwrap();
        let got = diagnose_failure(workspace.path(), "AC(s) not covered by any test: AC-14");
        assert!(got.is_none(), "AC-N should not be misread as a path");
    }

    #[test]
    fn diagnose_flags_missing_path() {
        let workspace = TempDir::new().unwrap();
        let got = diagnose_failure(workspace.path(), "missing required artifacts: tests/").unwrap();
        assert_eq!(got.paths.len(), 1);
        assert_eq!(got.paths[0].path, "tests");
        assert_eq!(got.paths[0].kind, "missing");
    }

    #[test]
    fn diagnose_unmasks_symlink_with_files_behind_it() {
        // Reproduces the chesstest case: gate said "tests/ has no files"
        // but tests is a symlink to a populated dir.
        let workspace = TempDir::new().unwrap();
        let real = workspace.path().join("src/test/kotlin");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("A.kt"), "// a").unwrap();
        fs::write(real.join("B.kt"), "// b").unwrap();
        // Relative symlink: tests -> src/test/kotlin
        std::os::unix::fs::symlink("src/test/kotlin", workspace.path().join("tests")).unwrap();

        let got =
            diagnose_failure(workspace.path(), "gate exit 1 | stderr: tests/ has no files | stdout:")
                .unwrap();
        let snap = got.paths.iter().find(|s| s.path == "tests").unwrap();
        assert_eq!(snap.kind, "symlink");
        assert_eq!(snap.symlink_target.as_deref(), Some("src/test/kotlin"));
        assert_eq!(snap.file_count, Some(2));
    }

    #[test]
    fn diagnose_caps_at_three_paths() {
        let workspace = TempDir::new().unwrap();
        let got = diagnose_failure(
            workspace.path(),
            "missing a/x.md b/y.md c/z.md d/w.md e/q.md",
        )
        .unwrap();
        assert_eq!(got.paths.len(), 3);
    }

    // -- signature & repetition detection ------------------------------------

    #[test]
    fn signature_masks_numbers_and_lowercases() {
        let a = signature("Gate exit 1 | tests/ has 0 files");
        let b = signature("gate exit 42 | tests/ has 99 files");
        assert_eq!(a, b);
    }

    #[test]
    fn signature_distinguishes_distinct_classes() {
        let a = signature("tests/ has no files");
        let b = signature("missing required artifacts: tests/");
        assert_ne!(a, b);
    }

    #[test]
    fn last_k_share_signature_false_with_too_few_entries() {
        let run_dir = TempDir::new().unwrap();
        append(run_dir.path(), "test", &entry(1, "tests/ has no files")).unwrap();
        assert!(!last_k_share_signature(run_dir.path(), "test", 2).unwrap());
    }

    #[test]
    fn last_k_share_signature_true_when_consecutive_match() {
        let run_dir = TempDir::new().unwrap();
        append(run_dir.path(), "test", &entry(1, "missing tests/")).unwrap();
        append(run_dir.path(), "test", &entry(2, "tests/ has 0 files")).unwrap();
        append(run_dir.path(), "test", &entry(3, "tests/ has 11 files")).unwrap();
        assert!(last_k_share_signature(run_dir.path(), "test", 2).unwrap());
    }

    #[test]
    fn last_k_share_signature_false_when_recent_pair_differs() {
        let run_dir = TempDir::new().unwrap();
        append(run_dir.path(), "test", &entry(1, "first")).unwrap();
        append(run_dir.path(), "test", &entry(2, "first")).unwrap();
        append(run_dir.path(), "test", &entry(3, "different")).unwrap();
        assert!(!last_k_share_signature(run_dir.path(), "test", 2).unwrap());
    }

    #[test]
    fn lessons_block_renders_context_subbullet() {
        let run_dir = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let mut e = entry(2, "tests/ has no files");
        e.context = Some(FailureContext {
            paths: vec![PathSnapshot {
                path: "tests".into(),
                kind: "symlink".into(),
                symlink_target: Some("src/test/kotlin".into()),
                file_count: Some(11),
            }],
        });
        append(run_dir.path(), "test", &e).unwrap();
        rewrite_workspace_lessons(workspace.path(), run_dir.path(), &["test"]).unwrap();
        let body = fs::read_to_string(workspace.path().join("CLAUDE.md")).unwrap();
        assert!(body.contains("└ tests: symlink → src/test/kotlin (11 file(s) inside)"));
    }
}
