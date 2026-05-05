use super::GateReport;
use crate::error::{RalphError, Result};
use crate::stage::Stage;
use std::path::Path;
use std::process::Command;

/// Execute a shell script as the dynamic gate.
/// Convention:
///   - exit 0 → pass
///   - exit non-zero → fail (stderr/stdout captured as reason)
///   - cwd is `workspace`
///   - env: RALPHLIKE_STAGE, RALPHLIKE_WORKSPACE
pub fn run_script(stage: &Stage, workspace: &Path, script: &Path) -> Result<GateReport> {
    let bash = which::which("bash").map_err(|_| {
        RalphError::Subprocess {
            cmd: "bash".into(),
            code: -1,
            stderr: "bash not found in PATH (required for gate scripts)".into(),
        }
    })?;

    let output = Command::new(&bash)
        .arg(script)
        .current_dir(workspace)
        .env("RALPHLIKE_STAGE", &stage.id)
        .env("RALPHLIKE_WORKSPACE", workspace)
        .output()
        .map_err(|e| RalphError::Subprocess {
            cmd: format!("bash {}", script.display()),
            code: -1,
            stderr: format!("spawn failed: {e}"),
        })?;

    if output.status.success() {
        Ok(GateReport::pass())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let reason = format!(
            "gate script exit {} | stderr: {} | stdout: {}",
            output.status.code().unwrap_or(-1),
            stderr.trim(),
            stdout.trim()
        );
        Ok(GateReport::fail(reason))
    }
}
