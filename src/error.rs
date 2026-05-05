use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, RalphError>;

#[derive(Debug, Error)]
pub enum RalphError {
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("yaml parse error in {path}: {source}")]
    YamlParse {
        path: PathBuf,
        #[source]
        source: serde_yaml::Error,
    },

    #[error("json parse error in {path}: {source}")]
    JsonParse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("config error: {0}")]
    Config(String),

    #[error("unknown stage '{0}' referenced in pipeline")]
    UnknownStage(String),

    #[error("pipeline definition invalid: {0}")]
    InvalidPipeline(String),

    #[error("stage '{stage}' missing required file: {path}")]
    StageFileMissing { stage: String, path: PathBuf },

    #[error("claude binary not found in PATH")]
    ClaudeNotFound,

    #[error("subprocess '{cmd}' failed (exit {code}): {stderr}")]
    Subprocess {
        cmd: String,
        code: i32,
        stderr: String,
    },

    #[error("gate failed for stage '{stage}': {reason}")]
    GateFailed { stage: String, reason: String },

    #[error("max retries exceeded for stage '{stage}' (attempts={attempts})")]
    MaxRetriesExceeded { stage: String, attempts: u32 },

    #[error("rollback exhausted: cannot retreat further from stage '{0}'")]
    RollbackExhausted(String),

    #[error("worktree error: {0}")]
    Worktree(String),

    #[error("trace error: {0}")]
    Trace(String),
}

impl RalphError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io { path: path.into(), source }
    }

    pub fn yaml(path: impl Into<PathBuf>, source: serde_yaml::Error) -> Self {
        Self::YamlParse { path: path.into(), source }
    }

    pub fn json(path: impl Into<PathBuf>, source: serde_json::Error) -> Self {
        Self::JsonParse { path: path.into(), source }
    }
}
