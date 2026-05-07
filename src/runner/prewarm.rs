//! Pre-warmed claude CLI processes.
//!
//! A "prewarmed" CLI is one that has been spawned with all its launch flags
//! (`--system-prompt`, `--model`, `--allowed-tools`, `--mcp-config`, …) but
//! whose stdin pipe is left open with nothing written to it. claude blocks
//! reading stdin in `-p` mode, so the bootstrap cost (Node startup, MCP
//! handshake, hooks/skills load) happens *now* while the previous stage's
//! claude is still running. When it's time to actually use the prewarm, the
//! caller writes the prompt to the held-open stdin and `take`s the Child
//! into the normal invoke path.
//!
//! Slot allocation is the orchestrator's job. This module just holds handles.

use crate::error::Result;
use std::collections::HashMap;
use std::process::Child;
use std::time::Instant;

/// One pre-spawned claude CLI for a specific stage. Owns the Child while
/// waiting; consumed by `take` at use time.
pub struct PrewarmedChild {
    pub child: Child,
    pub stage_id: String,
    pub started_at: Instant,
}

impl PrewarmedChild {
    /// Whether the underlying child is still running. A prewarmed CLI that
    /// errored out (e.g. MCP rejected) should not be returned to invoke —
    /// the caller falls back to a fresh spawn instead.
    pub fn is_alive(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => true,           // still running
            Ok(Some(_)) => false,       // already exited
            Err(_) => false,            // os reported error → assume dead
        }
    }

    /// Best-effort terminate. Used when this prewarm is no longer wanted
    /// (transition went to a different stage than predicted, or run is
    /// shutting down).
    pub fn cancel(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Map of `stage_id → PrewarmedChild`. One prewarm per stage at a time —
/// scheduling logic must check `contains` before adding.
///
/// On Drop, every remaining prewarm is killed. So a panic / early return /
/// run cancellation does not leak warm CLI processes.
#[derive(Default)]
pub struct PrewarmPool {
    by_stage: HashMap<String, PrewarmedChild>,
}

impl PrewarmPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.by_stage.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_stage.is_empty()
    }

    pub fn contains(&self, stage_id: &str) -> bool {
        self.by_stage.contains_key(stage_id)
    }

    /// Insert a new prewarm. If a prewarm for the same stage already exists,
    /// the previous one is cancelled and replaced — the caller is asserting
    /// the old one is no longer current.
    pub fn insert(&mut self, prewarmed: PrewarmedChild) -> Result<()> {
        let stage_id = prewarmed.stage_id.clone();
        if let Some(old) = self.by_stage.remove(&stage_id) {
            old.cancel();
        }
        self.by_stage.insert(stage_id, prewarmed);
        Ok(())
    }

    /// Remove and return the prewarm for `stage_id`, if any. Skips dead ones
    /// (which signal an error during bootstrap) so the caller's invoke path
    /// falls back to a fresh spawn instead of trying to write stdin to a
    /// zombie.
    pub fn take(&mut self, stage_id: &str) -> Option<PrewarmedChild> {
        let mut p = self.by_stage.remove(stage_id)?;
        if !p.is_alive() {
            // Don't reuse a dead prewarm — caller should spawn fresh.
            return None;
        }
        Some(p)
    }

    /// Kill every remaining prewarm. Call on rollback / escalation /
    /// transitions that invalidate every prediction at once.
    pub fn clear(&mut self) {
        for (_, p) in self.by_stage.drain() {
            p.cancel();
        }
    }
}

impl Drop for PrewarmPool {
    fn drop(&mut self) {
        self.clear();
    }
}

// Used in tests in this file plus by the runner integration tests.
#[doc(hidden)]
pub fn _new_for_test(stage_id: impl Into<String>, child: Child) -> PrewarmedChild {
    PrewarmedChild {
        child,
        stage_id: stage_id.into(),
        started_at: Instant::now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// Spawn `cat` with stdin piped — a stand-in for claude that reads
    /// stdin until EOF. Exact semantics of "warm but waiting" we want.
    fn spawn_cat() -> Child {
        Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn pool_starts_empty() {
        let p = PrewarmPool::new();
        assert!(p.is_empty());
        assert_eq!(p.len(), 0);
    }

    #[test]
    fn insert_and_take_roundtrip() {
        let mut pool = PrewarmPool::new();
        pool.insert(_new_for_test("review", spawn_cat())).unwrap();
        assert!(pool.contains("review"));
        let taken = pool.take("review").unwrap();
        assert_eq!(taken.stage_id, "review");
        assert!(!pool.contains("review"));
        taken.cancel();
    }

    #[test]
    fn take_missing_returns_none() {
        let mut pool = PrewarmPool::new();
        assert!(pool.take("nonexistent").is_none());
    }

    #[test]
    fn insert_replaces_old_prewarm_for_same_stage() {
        let mut pool = PrewarmPool::new();
        let first = spawn_cat();
        let first_pid = first.id();
        pool.insert(_new_for_test("fix", first)).unwrap();
        // Replacing should kill the first one.
        pool.insert(_new_for_test("fix", spawn_cat())).unwrap();
        // Give the OS a moment to reap.
        std::thread::sleep(std::time::Duration::from_millis(100));
        // We can't directly check that PID is reaped without raw libc, but
        // we can confirm the pool's stage_id maps to the *new* prewarm by
        // taking and inspecting. The replaced child was cancelled (kill+wait).
        let taken = pool.take("fix").unwrap();
        assert_ne!(
            taken.child.id(),
            first_pid,
            "replacement prewarm should be a different process"
        );
        taken.cancel();
    }

    #[test]
    fn dead_prewarm_is_not_returned_by_take() {
        let mut pool = PrewarmPool::new();
        // Spawn cat then immediately close its stdin so it exits.
        let mut cat = spawn_cat();
        drop(cat.stdin.take());
        // Wait for it to actually exit so try_wait sees Some.
        let _ = cat.wait();
        pool.insert(_new_for_test("plan", cat)).unwrap();
        assert!(
            pool.take("plan").is_none(),
            "take() must skip a dead prewarm (caller should spawn fresh)"
        );
    }

    #[test]
    fn clear_kills_all_prewarms() {
        let mut pool = PrewarmPool::new();
        pool.insert(_new_for_test("a", spawn_cat())).unwrap();
        pool.insert(_new_for_test("b", spawn_cat())).unwrap();
        assert_eq!(pool.len(), 2);
        pool.clear();
        assert!(pool.is_empty());
    }

    #[test]
    fn drop_kills_remaining_prewarms() {
        // Capture PIDs so we can audit after drop.
        let pids: Vec<u32>;
        {
            let mut pool = PrewarmPool::new();
            let a = spawn_cat();
            let b = spawn_cat();
            pids = vec![a.id(), b.id()];
            pool.insert(_new_for_test("a", a)).unwrap();
            pool.insert(_new_for_test("b", b)).unwrap();
        } // pool drops
        std::thread::sleep(std::time::Duration::from_millis(200));
        // Best-effort audit: try kill -0 on each pid; ESRCH means already
        // gone (success). Anything else means the process is still alive,
        // which would be a Drop bug.
        #[cfg(unix)]
        for pid in pids {
            let alive =
                unsafe { libc::kill(pid as i32, 0) == 0 };
            assert!(!alive, "prewarm pid {pid} survived Pool drop");
        }
    }
}
