use crate::error::{RalphError, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Manages a per-run git worktree.
///
/// Each run gets an isolated worktree under `<run_dir>/workspace`,
/// branched from the source repo's HEAD. On drop (unless `keep()` was called),
/// the worktree is removed via `git worktree remove --force`.
pub struct RunWorktree {
    source_repo: PathBuf,
    workspace: PathBuf,
    branch: String,
    keep_on_drop: bool,
}

impl RunWorktree {
    /// Create a new worktree at `workspace`, branched from `source_repo`'s HEAD.
    /// `branch` is the name of the new branch (typically `ralphlike/<run_id>`).
    pub fn create(source_repo: &Path, workspace: PathBuf, branch: String) -> Result<Self> {
        ensure_git_repo(source_repo)?;
        if let Some(parent) = workspace.parent() {
            std::fs::create_dir_all(parent).map_err(|e| RalphError::io(parent, e))?;
        }
        run_git(
            source_repo,
            &["worktree", "add", "-b", &branch],
            Some(&workspace),
        )?;
        Ok(Self {
            source_repo: source_repo.to_path_buf(),
            workspace,
            branch,
            keep_on_drop: false,
        })
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn branch(&self) -> &str {
        &self.branch
    }

    /// Don't auto-remove on drop (useful when keeping a successful run).
    pub fn keep(&mut self) {
        self.keep_on_drop = true;
    }

    /// Force-remove the worktree and delete the branch.
    /// Surfaces failures so callers (or `Drop`) can log them.
    pub fn cleanup(&self) -> Result<()> {
        run_git(&self.source_repo, &["worktree", "remove", "--force"], Some(&self.workspace))?;
        run_git(&self.source_repo, &["branch", "-D", &self.branch], None)?;
        Ok(())
    }
}

impl Drop for RunWorktree {
    fn drop(&mut self) {
        if self.keep_on_drop {
            return;
        }
        if let Err(e) = self.cleanup() {
            eprintln!(
                "ralphlike: warning: failed to clean up worktree {}: {e}",
                self.workspace.display()
            );
        }
    }
}

fn run_git(repo: &Path, args: &[&str], extra: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo).args(args);
    if let Some(p) = extra {
        cmd.arg(p);
    }
    let out = cmd.output().map_err(|e| RalphError::Worktree(format!("spawn git: {e}")))?;
    if !out.status.success() {
        return Err(RalphError::Worktree(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

fn ensure_git_repo(path: &Path) -> Result<()> {
    run_git(path, &["rev-parse", "--is-inside-work-tree"], None)
        .map_err(|_| RalphError::Worktree(format!("{} is not a git repo", path.display())))
}
