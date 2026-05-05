use crate::error::{RalphError, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One structured event in the run's `trace.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceEvent {
    RunStarted {
        run_id: String,
        pipeline: String,
        at: DateTime<Utc>,
    },
    RunFinished {
        run_id: String,
        success: bool,
        at: DateTime<Utc>,
    },
    StageStarted {
        stage: String,
        attempt: u32,
        at: DateTime<Utc>,
    },
    StageFinished {
        stage: String,
        attempt: u32,
        success: bool,
        duration_ms: u128,
        at: DateTime<Utc>,
    },
    ClaudeInvoked {
        stage: String,
        attempt: u32,
        model: String,
        cmd_preview: String,
        at: DateTime<Utc>,
    },
    GateChecked {
        stage: String,
        attempt: u32,
        passed: bool,
        reason: Option<String>,
        at: DateTime<Utc>,
    },
    StageFailed {
        stage: String,
        attempt: u32,
        error: String,
        at: DateTime<Utc>,
    },
    Rollback {
        from: String,
        to: String,
        at: DateTime<Utc>,
    },
    Escalation {
        stage: String,
        reason: String,
        at: DateTime<Utc>,
    },
}

/// Append-only JSON Lines tracer. Thread-safe (Mutex on file handle).
pub struct Tracer {
    path: PathBuf,
    file: Mutex<File>,
}

impl Tracer {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| RalphError::io(parent, e))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| RalphError::io(&path, e))?;
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn emit(&self, event: TraceEvent) -> Result<()> {
        let line = serde_json::to_string(&event)
            .map_err(|e| RalphError::Trace(format!("serialize event: {e}")))?;
        let mut file = self
            .file
            .lock()
            .map_err(|e| RalphError::Trace(format!("trace mutex poisoned: {e}")))?;
        writeln!(file, "{line}").map_err(|e| RalphError::io(&self.path, e))?;
        file.flush().map_err(|e| RalphError::io(&self.path, e))?;
        Ok(())
    }
}
