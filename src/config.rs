use crate::error::{RalphError, Result};
use crate::io::read_yaml;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Top-level pipeline definition (`pipeline.yaml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineConfig {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Ordered stage IDs forming the default sequence.
    pub stages: Vec<String>,
    /// Default per-stage settings — overridable in each stage's `stage.toml`.
    #[serde(default)]
    pub defaults: StageDefaults,
    /// Where to write run artifacts. Defaults to `./runs`.
    #[serde(default = "default_runs_dir")]
    pub runs_dir: PathBuf,
    /// Directory containing stage definitions. Defaults to `./stages`.
    #[serde(default = "default_stages_dir")]
    pub stages_dir: PathBuf,
}

fn default_runs_dir() -> PathBuf {
    PathBuf::from("runs")
}

fn default_stages_dir() -> PathBuf {
    PathBuf::from("stages")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StageDefaults {
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub failure_policy: FailurePolicy,
    /// Default permission mode passed to claude (acceptEdits / bypassPermissions / ...).
    /// Stage-level `permission_mode` overrides this. None = let claude decide.
    #[serde(default)]
    pub permission_mode: Option<String>,
}

fn default_max_retries() -> u32 {
    3
}

fn default_model() -> String {
    "sonnet".to_string()
}

/// What to do when a gate fails after `max_retries` attempts.
/// 3-B: Retry → Rollback (then exhaustion).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    /// Retry the same stage; abort on exhaustion.
    Retry,
    /// Retry the same stage; on exhaustion, roll back to the previous stage.
    #[default]
    RetryThenRollback,
    /// Retry, then escalate to human (writes a marker file and exits).
    RetryThenEscalate,
}

impl PipelineConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut cfg: PipelineConfig = read_yaml(path)?;
        cfg.resolve_paths(path);
        cfg.validate()?;
        Ok(cfg)
    }

    /// Resolve `stages_dir` relative to the pipeline.yaml's parent so the
    /// pipeline is portable to any invocation cwd. `runs_dir` stays relative
    /// to the cwd (output goes where the user invokes from).
    ///
    /// `Path::new("pipeline.yaml").parent()` is `Some("")`, which `join()`
    /// silently keeps as a relative path — that breaks downstream code that
    /// `cd`s into the worktree (e.g. gate scripts can no longer find
    /// `stages/<id>/gate.sh`). We canonicalize first so a bare filename
    /// always resolves to an absolute base.
    fn resolve_paths(&mut self, pipeline_path: &Path) {
        if !self.stages_dir.is_relative() {
            return;
        }
        let base = pipeline_path
            .canonicalize()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| std::env::current_dir().ok());
        if let Some(base) = base {
            self.stages_dir = base.join(&self.stages_dir);
        }
    }

    fn validate(&self) -> Result<()> {
        if self.stages.is_empty() {
            return Err(RalphError::InvalidPipeline(
                "`stages` must not be empty".into(),
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for s in &self.stages {
            if !seen.insert(s) {
                return Err(RalphError::InvalidPipeline(format!(
                    "duplicate stage '{s}' in pipeline.yaml"
                )));
            }
        }
        Ok(())
    }
}

/// Per-stage definition (`stages/<id>/stage.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageManifest {
    pub id: String,
    #[serde(default)]
    pub description: Option<String>,

    /// Override for the global model (e.g. "opus" for spec, "haiku" for review).
    #[serde(default)]
    pub model: Option<String>,

    /// Override for the global max_retries.
    #[serde(default)]
    pub max_retries: Option<u32>,

    /// Override for the global failure policy.
    #[serde(default)]
    pub failure_policy: Option<FailurePolicy>,

    /// Tool restrictions applied via `--allowed-tools`.
    /// Empty = inherit (no restriction).
    #[serde(default)]
    pub allowed_tools: Vec<String>,

    /// `--disallowed-tools`.
    #[serde(default)]
    pub disallowed_tools: Vec<String>,

    /// Permission mode passed to claude (`acceptEdits`, `bypassPermissions`, ...).
    #[serde(default)]
    pub permission_mode: Option<String>,

    /// Optional per-stage budget cap (USD).
    #[serde(default)]
    pub max_budget_usd: Option<f64>,

    /// Artifact paths (relative to workspace) that the gate requires to exist.
    #[serde(default)]
    pub required_artifacts: Vec<PathBuf>,

    /// Path (relative to stage dir) to the dynamic gate script.
    /// If absent, only artifact existence is checked.
    #[serde(default)]
    pub gate_script: Option<PathBuf>,

    /// When set, after this stage's gate passes the orchestrator jumps back
    /// to `loop_back.to` until this stage has completed `max_iterations`
    /// times in total. Drives the review→fix cycle.
    #[serde(default)]
    pub loop_back: Option<StageLoopBack>,
}

/// Cycle this stage with an earlier partner stage a fixed number of times.
/// Encoded on the *cycling* stage (e.g. `fix`), pointing at its partner
/// (e.g. `review`). Termination is by iteration count only — verdict /
/// gate-content does not short-circuit the loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageLoopBack {
    /// Stage id to jump back to after each successful run of this stage,
    /// up to but not including the final iteration.
    pub to: String,
    /// Total number of times this stage runs. Must be ≥ 1.
    pub max_iterations: u32,
}

impl StageManifest {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        read_yaml(path.as_ref())
    }
}
