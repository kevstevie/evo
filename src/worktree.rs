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
    /// `branch` is the name of the new branch (typically `evo/<run_id>`).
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
        install_precommit_hook(source_repo, &workspace)?;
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

    /// Merge this worktree's branch into the source repo's current HEAD
    /// branch. Tries fast-forward first; falls back to a merge commit. On
    /// conflict, runs `git merge --abort` so the user's main repo isn't left
    /// in a half-merged state, then returns an error. The worktree itself is
    /// not touched — callers can still inspect it after a failed merge.
    pub fn merge_into_source(&self) -> Result<()> {
        // Fast-forward if possible — silent success keeps history linear.
        let ff = Command::new("git")
            .current_dir(&self.source_repo)
            .args(["merge", "--ff-only", &self.branch])
            .output()
            .map_err(|e| RalphError::Worktree(format!("spawn git merge --ff-only: {e}")))?;
        if ff.status.success() {
            return Ok(());
        }

        // Diverged — make a merge commit so the run is one auditable node.
        let msg = format!("evo: merge {}", self.branch);
        let merge = Command::new("git")
            .current_dir(&self.source_repo)
            .args(["merge", "--no-ff", "-m", &msg, &self.branch])
            .output()
            .map_err(|e| RalphError::Worktree(format!("spawn git merge --no-ff: {e}")))?;
        if merge.status.success() {
            return Ok(());
        }

        // Probably a conflict. Roll back the partial merge so the source repo
        // is left clean; the worktree stays intact for human inspection.
        let _ = Command::new("git")
            .current_dir(&self.source_repo)
            .args(["merge", "--abort"])
            .status();

        Err(RalphError::Worktree(format!(
            "merge of {} into source repo failed (likely conflict): {}",
            self.branch,
            String::from_utf8_lossy(&merge.stderr).trim()
        )))
    }
}

impl Drop for RunWorktree {
    fn drop(&mut self) {
        if self.keep_on_drop {
            return;
        }
        if let Err(e) = self.cleanup() {
            eprintln!(
                "evo: warning: failed to clean up worktree {}: {e}",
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

/// Render the pre-commit hook with build caches pointed at a shared location
/// outside the worktree. Each run gets a fresh worktree (no `target/`,
/// `.gradle/`, etc.), so without this every cargo/gradle invocation inside
/// the precommit hook compiles from zero. We park the caches under
/// `<source_repo>/.evo/cache/<tool>` so they (a) survive worktree teardown,
/// (b) are scoped to the project, and (c) don't clash with the developer's
/// own `target/` in the source repo.
fn render_precommit_hook(source_repo: &Path) -> String {
    let cache_root = source_repo.join(".evo").join("cache");
    let cargo = cache_root.join("cargo-target");
    let gradle = cache_root.join("gradle-user-home");
    format!(
        r#"#!/usr/bin/env bash
# evo pre-commit: enforce build/test/lint before any commit succeeds.
set -euo pipefail

# Shared build caches across runs (worktrees are ephemeral; caches are not).
export CARGO_TARGET_DIR="${{CARGO_TARGET_DIR:-{cargo}}}"
export GRADLE_USER_HOME="${{GRADLE_USER_HOME:-{gradle}}}"

if [ -f ".evo/precommit.sh" ]; then
  exec bash .evo/precommit.sh
fi

# Default detection for common build systems (best-effort).
if [ -x "./gradlew" ]; then exec ./gradlew test; fi
if [ -f "build.gradle.kts" ] || [ -f "build.gradle" ]; then exec gradle test; fi
if [ -f "Cargo.toml" ]; then exec cargo test --quiet; fi
if [ -f "package.json" ]; then exec npm test --silent; fi

echo "evo precommit: no .evo/precommit.sh and no recognized build system; failing closed" >&2
exit 1
"#,
        cargo = cargo.display(),
        gradle = gradle.display(),
    )
}

/// Install the embedded pre-commit hook into the worktree under `.evo/hooks/`,
/// then point *this worktree's* `core.hooksPath` at that directory using
/// per-worktree config (`extensions.worktreeConfig`). This is required for
/// concurrent runs: a plain `git config core.hooksPath` writes to the shared
/// repo config and the last writer wins, so two simultaneous worktrees would
/// fight over the same key. With `--worktree`, each worktree's setting lives
/// in `.git/worktrees/<name>/config.worktree` and stays isolated.
fn install_precommit_hook(source_repo: &Path, workspace: &Path) -> Result<()> {
    let hooks_dir = workspace.join(".evo").join("hooks");
    std::fs::create_dir_all(&hooks_dir).map_err(|e| RalphError::io(&hooks_dir, e))?;
    let hook = hooks_dir.join("pre-commit");
    std::fs::write(&hook, render_precommit_hook(source_repo))
        .map_err(|e| RalphError::io(&hook, e))?;
    set_executable(&hook)?;

    // One-time enable on the source repo. Idempotent: setting the same value
    // again is a no-op, and concurrent setters race on a value they all agree
    // on, so this is safe to call from every run.
    run_git(
        source_repo,
        &["config", "extensions.worktreeConfig", "true"],
        None,
    )?;
    run_git(
        workspace,
        &["config", "--worktree", "core.hooksPath", ".evo/hooks"],
        None,
    )?;
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .map_err(|e| RalphError::io(path, e))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).map_err(|e| RalphError::io(path, e))
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn init_repo(dir: &Path) {
        Command::new("git").arg("init").current_dir(dir).output().unwrap();
        Command::new("git")
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ])
            .current_dir(dir)
            .output()
            .unwrap();
    }

    #[test]
    fn create_installs_precommit_hook_and_hookspath() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let workspace = tmp.path().join("ws");
        let _wt =
            RunWorktree::create(&repo, workspace.clone(), "evo/test-hook".into()).unwrap();

        let hook = workspace.join(".evo/hooks/pre-commit");
        assert!(hook.exists(), "hook should be installed at {hook:?}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&hook).unwrap().permissions().mode();
            assert!(mode & 0o111 != 0, "hook should be executable: {mode:o}");
        }

        let out = Command::new("git")
            .args(["config", "core.hooksPath"])
            .current_dir(&workspace)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), ".evo/hooks");
    }

    #[test]
    fn precommit_hook_exports_shared_cache_paths_outside_worktree() {
        let source = PathBuf::from("/srv/myrepo");
        let hook = render_precommit_hook(&source);

        // CARGO_TARGET_DIR / GRADLE_USER_HOME both point inside the source
        // repo, not the worktree, so the cache survives worktree teardown.
        assert!(
            hook.contains("CARGO_TARGET_DIR=\"${CARGO_TARGET_DIR:-/srv/myrepo/.evo/cache/cargo-target}\""),
            "missing CARGO_TARGET_DIR export: {hook}"
        );
        assert!(
            hook.contains("GRADLE_USER_HOME=\"${GRADLE_USER_HOME:-/srv/myrepo/.evo/cache/gradle-user-home}\""),
            "missing GRADLE_USER_HOME export: {hook}"
        );
        // The exports must come *before* the build-system dispatch so the
        // exec'd cargo/gradle inherit them.
        let cargo_pos = hook.find("export CARGO_TARGET_DIR").unwrap();
        let dispatch_pos = hook.find("if [ -x \"./gradlew\" ]").unwrap();
        assert!(
            cargo_pos < dispatch_pos,
            "exports must precede build dispatch"
        );
    }

    #[test]
    fn precommit_hook_respects_user_override_of_cargo_target_dir() {
        let hook = render_precommit_hook(Path::new("/anywhere"));
        // `${VAR:-default}` form means a user-provided env wins. This lets
        // someone share the cache with their normal dev `cargo build` by
        // exporting CARGO_TARGET_DIR themselves.
        assert!(
            hook.contains("CARGO_TARGET_DIR:-"),
            "must use :- so caller env wins"
        );
    }

    #[test]
    fn precommit_hook_fails_closed_with_no_build_system() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let workspace = tmp.path().join("ws");
        let _wt =
            RunWorktree::create(&repo, workspace.clone(), "evo/test-fail-closed".into()).unwrap();

        // Stage an empty change so commit has something to do.
        std::fs::write(workspace.join("touch.txt"), "x").unwrap();
        let add = Command::new("git")
            .args(["add", "-A"])
            .current_dir(&workspace)
            .status()
            .unwrap();
        assert!(add.success());

        // No .evo/precommit.sh and no recognized build system → hook exits 1 → commit fails.
        let commit = Command::new("git")
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-m",
                "should be rejected",
            ])
            .current_dir(&workspace)
            .output()
            .unwrap();
        assert!(
            !commit.status.success(),
            "commit should be rejected by hook; stderr={}",
            String::from_utf8_lossy(&commit.stderr)
        );
    }

    #[test]
    fn concurrent_worktrees_keep_isolated_hookspath() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let ws1 = tmp.path().join("ws1");
        let ws2 = tmp.path().join("ws2");
        let _wt1 =
            RunWorktree::create(&repo, ws1.clone(), "evo/concurrent-1".into()).unwrap();
        let _wt2 =
            RunWorktree::create(&repo, ws2.clone(), "evo/concurrent-2".into()).unwrap();

        // Each worktree resolves its own core.hooksPath even after the second
        // create. With shared-config writes the second create would clobber
        // the first; with --worktree they stay isolated.
        for ws in [&ws1, &ws2] {
            let out = Command::new("git")
                .args(["config", "--get", "core.hooksPath"])
                .current_dir(ws)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                ".evo/hooks",
                "worktree {ws:?} lost its hookspath"
            );
        }

        // The shared repo config (--local, not --worktree) must NOT carry
        // core.hooksPath — otherwise a future non-evo worktree on this repo
        // would inherit our path and break.
        let out = Command::new("git")
            .args(["config", "--local", "--get", "core.hooksPath"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            !out.status.success() || out.stdout.is_empty(),
            "shared repo config leaked core.hooksPath: stdout={:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    /// Add a tracked file with given content and commit it inside `dir`.
    fn commit_file(dir: &Path, name: &str, body: &str, msg: &str) {
        std::fs::write(dir.join(name), body).unwrap();
        let add = Command::new("git")
            .args(["add", name])
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(add.success());
        // Bypass the worktree's pre-commit hook (which would try gradle/cargo
        // tests) — these tests aren't about the hook, they're about merge.
        let commit = Command::new("git")
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-m",
                msg,
            ])
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(commit.success(), "commit-file failed in {dir:?}");
    }

    fn current_head_subject(dir: &Path) -> String {
        let out = Command::new("git")
            .args(["log", "-1", "--pretty=%s"])
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn merge_into_source_fast_forwards_when_main_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let workspace = tmp.path().join("ws");
        let wt =
            RunWorktree::create(&repo, workspace.clone(), "evo/ff-test".into()).unwrap();

        // Add a commit on the worktree branch only.
        commit_file(&workspace, "from_wt.txt", "hi", "evo: implement");

        wt.merge_into_source().unwrap();
        // Source repo's HEAD should now have the worktree commit as its tip.
        assert_eq!(current_head_subject(&repo), "evo: implement");
    }

    #[test]
    fn merge_into_source_creates_merge_commit_when_diverged() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let workspace = tmp.path().join("ws");
        let wt =
            RunWorktree::create(&repo, workspace.clone(), "evo/diverge-test".into()).unwrap();

        // Both sides advance with non-conflicting changes.
        commit_file(&workspace, "from_wt.txt", "wt", "evo: implement");
        commit_file(&repo, "from_main.txt", "main", "main: hotfix");

        wt.merge_into_source().unwrap();
        // Tip should be a merge commit with our auto-generated message.
        let subject = current_head_subject(&repo);
        assert!(
            subject.starts_with("evo: merge "),
            "expected merge commit, got: {subject}"
        );
    }

    #[test]
    fn merge_into_source_aborts_on_conflict_and_leaves_clean_main() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        // Make a base file in main that both sides will edit conflictingly.
        commit_file(&repo, "shared.txt", "base\n", "base");

        let workspace = tmp.path().join("ws");
        let wt =
            RunWorktree::create(&repo, workspace.clone(), "evo/conflict-test".into()).unwrap();

        commit_file(&workspace, "shared.txt", "from worktree\n", "evo: implement");
        commit_file(&repo, "shared.txt", "from main\n", "main: edit");

        let err = wt.merge_into_source().unwrap_err();
        assert!(
            format!("{err}").contains("merge of"),
            "unexpected error: {err}"
        );
        // Main repo must not be in a half-merged state — MERGE_HEAD should be gone.
        let merge_head = repo.join(".git/MERGE_HEAD");
        assert!(
            !merge_head.exists(),
            "merge --abort should have cleared MERGE_HEAD"
        );
    }
}
