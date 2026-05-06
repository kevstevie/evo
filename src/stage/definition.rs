use crate::config::{FailurePolicy, PipelineConfig, StageDefaults, StageLoopBack, StageManifest};
use crate::error::{RalphError, Result};
use crate::io::read_text;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub type StageId = String;

/// A fully-resolved stage: manifest merged with pipeline defaults,
/// plus the loaded prompt files.
#[derive(Debug, Clone)]
pub struct Stage {
    pub id: StageId,
    pub dir: PathBuf,
    pub system_prompt: String,
    pub user_prompt: String,
    pub model: String,
    pub max_retries: u32,
    pub failure_policy: FailurePolicy,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub permission_mode: Option<String>,
    pub max_budget_usd: Option<f64>,
    pub required_artifacts: Vec<PathBuf>,
    pub gate_script: Option<PathBuf>,
    pub loop_back: Option<StageLoopBack>,
}

impl Stage {
    /// Load a stage from `<stages_dir>/<id>/`.
    /// Required files: `stage.toml`, `system_prompt.md`, `user_prompt.md`.
    /// `gate.sh` is loaded if `manifest.gate_script` is set.
    pub fn load(id: &str, stages_dir: &Path, defaults: &StageDefaults) -> Result<Self> {
        let dir = stages_dir.join(id);
        let manifest_path = dir.join("stage.yaml");
        let manifest = StageManifest::load(&manifest_path).map_err(|e| missing_to_stage(e, id))?;

        if manifest.id != id {
            return Err(RalphError::Config(format!(
                "stage id mismatch: directory '{id}' contains manifest with id '{}'",
                manifest.id
            )));
        }

        let system_prompt = read_stage_file(&dir.join("system_prompt.md"), id)?;
        let user_prompt = read_stage_file(&dir.join("user_prompt.md"), id)?;

        Ok(Stage {
            id: manifest.id,
            dir: dir.clone(),
            system_prompt,
            user_prompt,
            model: manifest.model.unwrap_or_else(|| defaults.model.clone()),
            max_retries: manifest.max_retries.unwrap_or(defaults.max_retries),
            failure_policy: manifest.failure_policy.unwrap_or(defaults.failure_policy),
            allowed_tools: manifest.allowed_tools,
            disallowed_tools: manifest.disallowed_tools,
            permission_mode: manifest.permission_mode.or_else(|| defaults.permission_mode.clone()),
            max_budget_usd: manifest.max_budget_usd,
            required_artifacts: manifest.required_artifacts,
            gate_script: manifest.gate_script.map(|p| dir.join(p)),
            loop_back: manifest.loop_back,
        })
    }

    /// Load every stage referenced in a pipeline, in order.
    pub fn load_all(cfg: &PipelineConfig) -> Result<Vec<Stage>> {
        cfg.stages
            .iter()
            .map(|id| Stage::load(id, &cfg.stages_dir, &cfg.defaults))
            .collect()
    }
}

fn read_stage_file(path: &Path, stage: &str) -> Result<String> {
    read_text(path).map_err(|e| missing_to_stage(e, stage))
}

/// Promote `Io(NotFound)` errors to a clearer `StageFileMissing`.
fn missing_to_stage(err: RalphError, stage: &str) -> RalphError {
    match &err {
        RalphError::Io { path, source } if source.kind() == ErrorKind::NotFound => {
            RalphError::StageFileMissing {
                stage: stage.to_string(),
                path: path.clone(),
            }
        }
        _ => err,
    }
}
