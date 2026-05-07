use crate::config::{FailurePolicy, PipelineConfig, StageDefaults, StageLoopBack, StageManifest};
use crate::error::{RalphError, Result};
use crate::io::read_text;
use std::collections::HashMap;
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
    pub required_artifacts: Vec<PathBuf>,
    pub inline_artifacts: Vec<PathBuf>,
    pub gate_script: Option<PathBuf>,
    pub mcp_config: Option<PathBuf>,
    pub loop_back: Option<StageLoopBack>,
}

impl Stage {
    /// Load a stage from `<stages_dir>/<id>/`.
    /// Required files: `stage.toml`, `system_prompt.md`, `user_prompt.md`.
    /// `gate.sh` is loaded if `manifest.gate_script` is set.
    pub fn load(
        id: &str,
        stages_dir: &Path,
        defaults: &StageDefaults,
        common_preamble: Option<&str>,
    ) -> Result<Self> {
        let dir = stages_dir.join(id);
        let manifest_path = dir.join("stage.yaml");
        let manifest = StageManifest::load(&manifest_path).map_err(|e| missing_to_stage(e, id))?;

        if manifest.id != id {
            return Err(RalphError::Config(format!(
                "stage id mismatch: directory '{id}' contains manifest with id '{}'",
                manifest.id
            )));
        }

        let stage_prompt = read_stage_file(&dir.join("system_prompt.md"), id)?;
        let user_prompt = read_stage_file(&dir.join("user_prompt.md"), id)?;
        let system_prompt = compose_system_prompt(common_preamble, &stage_prompt);
        let system_prompt = apply_template_vars(&system_prompt, &manifest.template_vars)
            .map_err(|e| RalphError::Config(format!("stage '{id}': {e}")))?;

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
            required_artifacts: manifest.required_artifacts,
            inline_artifacts: manifest.inline_artifacts,
            gate_script: manifest.gate_script.map(|p| dir.join(p)),
            mcp_config: manifest.mcp_config.map(|p| dir.join(p)),
            loop_back: manifest.loop_back,
        })
    }

    /// Load every stage referenced in a pipeline, in order.
    pub fn load_all(cfg: &PipelineConfig) -> Result<Vec<Stage>> {
        let preamble = cfg.common_preamble.as_deref();
        cfg.stages
            .iter()
            .map(|id| Stage::load(id, &cfg.stages_dir, &cfg.defaults, preamble))
            .collect()
    }
}

/// Compose the final system prompt from `[common_preamble]` + stage prompt.
/// The separator is fixed (`\n\n---\n\n`) so the preamble's ending byte
/// position is identical across all stages — that's the prefix the prompt
/// cache can actually share.
fn compose_system_prompt(preamble: Option<&str>, stage_prompt: &str) -> String {
    match preamble.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => format!("{p}\n\n---\n\n{stage_prompt}"),
        None => stage_prompt.to_string(),
    }
}

/// Substitute `{{key}}` placeholders in `text` with the values from `vars`.
/// Errors on any `{{...}}` whose key isn't declared in `vars` so that a
/// typo or missing config never silently leaves a literal placeholder in
/// the prompt sent to claude. An unmatched opening `{{` (no closing `}}`)
/// is treated as a literal — only complete `{{key}}` markers are touched.
fn apply_template_vars(text: &str, vars: &HashMap<String, String>) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_at) = rest.find("{{") {
        out.push_str(&rest[..open_at]);
        let after_open = &rest[open_at + 2..];
        let Some(close_at) = after_open.find("}}") else {
            // No closing brace anywhere ahead — keep the rest verbatim and
            // stop scanning. (A stray "{{" in prose shouldn't fail loading.)
            out.push_str(&rest[open_at..]);
            return Ok(out);
        };
        let key = after_open[..close_at].trim();
        match vars.get(key) {
            Some(value) => out.push_str(value),
            None => {
                return Err(RalphError::Config(format!(
                    "system_prompt references undefined template variable '{{{{{key}}}}}'; \
                     declare it under `template_vars:` in stage.yaml"
                )));
            }
        }
        rest = &after_open[close_at + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_without_preamble_is_passthrough() {
        assert_eq!(compose_system_prompt(None, "stage body"), "stage body");
        assert_eq!(compose_system_prompt(Some(""), "stage body"), "stage body");
        assert_eq!(compose_system_prompt(Some("   \n  "), "stage body"), "stage body");
    }

    #[test]
    fn compose_with_preamble_prepends_with_fixed_separator() {
        let out = compose_system_prompt(Some("PRE"), "BODY");
        assert_eq!(out, "PRE\n\n---\n\nBODY");
    }

    #[test]
    fn compose_is_byte_stable_across_stage_bodies() {
        // Two different stages with the same preamble share a byte-identical
        // prefix up through the separator. That prefix is what the API's
        // prompt cache can hit on, so we lock the contract here.
        let a = compose_system_prompt(Some("PRE"), "stage A body");
        let b = compose_system_prompt(Some("PRE"), "stage B body");
        let common = "PRE\n\n---\n\n";
        assert!(a.starts_with(common));
        assert!(b.starts_with(common));
    }

    #[test]
    fn template_vars_replace_all_occurrences() {
        let mut vars = HashMap::new();
        vars.insert("a".to_string(), "X".to_string());
        vars.insert("b".to_string(), "Y".to_string());
        let out = apply_template_vars("{{a}} and {{b}}, then {{a}} again", &vars).unwrap();
        assert_eq!(out, "X and Y, then X again");
    }

    #[test]
    fn template_vars_passthrough_when_no_placeholders() {
        let vars = HashMap::new();
        let out = apply_template_vars("plain text, no braces", &vars).unwrap();
        assert_eq!(out, "plain text, no braces");
    }

    #[test]
    fn template_vars_missing_key_errors_loudly() {
        let vars = HashMap::new();
        let err = apply_template_vars("hello {{name}}", &vars).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("undefined template variable") && msg.contains("name"),
            "unhelpful error: {msg}"
        );
    }

    #[test]
    fn template_vars_tolerate_unmatched_opening_brace() {
        // A stray "{{" in prose with no closing must not abort loading.
        let vars = HashMap::new();
        let out = apply_template_vars("partial {{ no close", &vars).unwrap();
        assert_eq!(out, "partial {{ no close");
    }

    #[test]
    fn template_vars_trim_whitespace_in_key() {
        let mut vars = HashMap::new();
        vars.insert("k".to_string(), "v".to_string());
        // Both compact and spaced forms should resolve.
        assert_eq!(apply_template_vars("{{k}}", &vars).unwrap(), "v");
        assert_eq!(apply_template_vars("{{ k }}", &vars).unwrap(), "v");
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
