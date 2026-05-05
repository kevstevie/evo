use super::GateReport;
use crate::error::Result;
use crate::stage::Stage;
use std::path::Path;

/// Verify every `required_artifact` exists relative to `workspace`.
/// This is the cheapest gate; runs before dynamic verification.
pub fn check_required(stage: &Stage, workspace: &Path) -> Result<GateReport> {
    let missing: Vec<String> = stage
        .required_artifacts
        .iter()
        .filter(|rel| !workspace.join(rel).exists())
        .map(|p| p.display().to_string())
        .collect();

    if missing.is_empty() {
        Ok(GateReport::pass())
    } else {
        Ok(GateReport::fail(format!(
            "missing required artifacts: {}",
            missing.join(", ")
        )))
    }
}
