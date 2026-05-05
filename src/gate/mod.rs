pub mod artifact;
pub mod dynamic;

use crate::error::Result;
use crate::stage::Stage;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct GateReport {
    pub passed: bool,
    pub reason: Option<String>,
}

impl GateReport {
    pub fn pass() -> Self {
        Self { passed: true, reason: None }
    }
    pub fn fail(reason: impl Into<String>) -> Self {
        Self { passed: false, reason: Some(reason.into()) }
    }
}

/// Run all configured gates for a stage:
/// 1. artifact existence check (always)
/// 2. dynamic gate script (if configured)
///
/// First failure short-circuits.
pub fn check(stage: &Stage, workspace: &Path) -> Result<GateReport> {
    let report = artifact::check_required(stage, workspace)?;
    if !report.passed {
        return Ok(report);
    }
    if let Some(script) = &stage.gate_script {
        return dynamic::run_script(stage, workspace, script);
    }
    Ok(GateReport::pass())
}
