use crate::error::Result;
use crate::io::{read_json_optional, write_json_atomic};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Pending,
    Running,
    Completed,
    /// Gate failed; about to retry or escalate.
    Failed,
    /// Rolled back to a previous stage.
    RolledBack,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageRecord {
    pub status: StageStatus,
    pub attempts: u32,
    pub last_started_at: Option<DateTime<Utc>>,
    pub last_completed_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// How many times this stage has fully completed (gate passed). Used by
    /// `Stage::loop_back` to drive review→fix cycles. Defaults to 0 for
    /// backward-compat with state.json files written before loop support.
    #[serde(default)]
    pub loop_iteration: u32,
}

impl Default for StageRecord {
    fn default() -> Self {
        Self {
            status: StageStatus::Pending,
            attempts: 0,
            last_started_at: None,
            last_completed_at: None,
            last_error: None,
            loop_iteration: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub pipeline: String,
    /// Index into pipeline.stages.
    pub current_stage_index: usize,
    pub stages: HashMap<String, StageRecord>,
    pub finished: bool,
}

impl RunState {
    pub fn new(pipeline: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            run_id: Uuid::new_v4().to_string(),
            created_at: now,
            updated_at: now,
            pipeline: pipeline.into(),
            current_stage_index: 0,
            stages: HashMap::new(),
            finished: false,
        }
    }

    pub fn record_mut(&mut self, stage_id: &str) -> &mut StageRecord {
        self.stages.entry(stage_id.to_string()).or_default()
    }

    pub fn touch(&mut self) {
        self.updated_at = Utc::now();
    }
}

/// Serialize/deserialize `RunState` to a JSON file (`state.json`).
pub struct StateStore {
    path: PathBuf,
}

impl StateStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Option<RunState>> {
        read_json_optional(&self.path)
    }

    pub fn save(&self, state: &RunState) -> Result<()> {
        write_json_atomic(&self.path, state)
    }
}
