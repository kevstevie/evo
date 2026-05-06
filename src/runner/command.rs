use crate::error::{RalphError, Result};
use crate::runner::stream;
use crate::stage::Stage;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub duration: Duration,
}

impl RunOutcome {
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }
}

pub struct ClaudeRunner {
    binary: PathBuf,
}

impl ClaudeRunner {
    pub fn discover() -> Result<Self> {
        let binary = which::which("claude").map_err(|_| RalphError::ClaudeNotFound)?;
        Ok(Self { binary })
    }

    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Invoke claude with the stage's prompts and constraints. claude is
    /// run with `--output-format stream-json --verbose` so each event
    /// (system/assistant/user/result) lands on stdout as one JSON line; we
    /// pump those through `stream::pump` to render a human-readable trace
    /// to the parent's stderr live, and capture the final assistant text
    /// as `RunOutcome.stdout`.
    ///
    /// claude's stderr is inherited so any framework-level diagnostics
    /// still surface unmodified. The user prompt is fed via stdin to avoid
    /// clashing with multi-value flags like `--allowed-tools`.
    pub fn invoke(
        &self,
        stage: &Stage,
        workspace: &Path,
        extra_user_context: Option<&str>,
    ) -> Result<RunOutcome> {
        let user_prompt = match extra_user_context {
            Some(extra) => format!("{}\n\n---\n\n{}", stage.user_prompt, extra),
            None => stage.user_prompt.clone(),
        };

        let mut cmd = self.build_command(stage, workspace);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        let start = Instant::now();
        let mut child = cmd.spawn().map_err(|e| RalphError::Subprocess {
            cmd: format!("{} (claude)", self.binary.display()),
            code: -1,
            stderr: format!("spawn failed: {e}"),
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            stdin.write_all(user_prompt.as_bytes()).map_err(|e| RalphError::Subprocess {
                cmd: "claude (stdin write)".into(),
                code: -1,
                stderr: e.to_string(),
            })?;
            // dropping `stdin` here closes the pipe so claude proceeds.
        }

        let stdout_handle = child.stdout.take().ok_or_else(|| RalphError::Subprocess {
            cmd: "claude (stdout pipe)".into(),
            code: -1,
            stderr: "child stdout missing".into(),
        })?;
        let reader = BufReader::new(stdout_handle);
        let stderr = std::io::stderr();
        let mut sink = stderr.lock();
        let summary = stream::pump(reader, &mut sink, &stage.id).map_err(|e| {
            RalphError::Subprocess {
                cmd: "claude (stream render)".into(),
                code: -1,
                stderr: e.to_string(),
            }
        })?;

        let status = child.wait().map_err(|e| RalphError::Subprocess {
            cmd: "claude (wait)".into(),
            code: -1,
            stderr: e.to_string(),
        })?;

        Ok(RunOutcome {
            exit_code: status.code().unwrap_or(-1),
            stdout: summary.final_text,
            duration: start.elapsed(),
        })
    }

    /// Build the `Command` without spawning. Pure construction; the caller
    /// pipes the user prompt via stdin (avoids `--allowed-tools <tools...>`
    /// swallowing a positional arg).
    pub fn build_command(&self, stage: &Stage, workspace: &Path) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.current_dir(workspace);

        cmd.arg("-p");
        cmd.args(["--output-format", "stream-json"]);
        cmd.arg("--verbose");
        cmd.args(["--model", &stage.model]);
        cmd.args(["--system-prompt", &stage.system_prompt]);

        if !stage.allowed_tools.is_empty() {
            cmd.arg("--allowed-tools").arg(stage.allowed_tools.join(","));
        }
        if !stage.disallowed_tools.is_empty() {
            cmd.arg("--disallowed-tools")
                .arg(stage.disallowed_tools.join(","));
        }
        if let Some(mode) = &stage.permission_mode {
            cmd.args(["--permission-mode", mode]);
        }
        if let Some(budget) = stage.max_budget_usd {
            cmd.arg("--max-budget-usd").arg(format!("{budget}"));
        }
        cmd
    }

    /// Short, log-friendly preview of the command that would be run.
    pub fn preview(&self, stage: &Stage) -> String {
        let tools = if stage.allowed_tools.is_empty() {
            "default".to_string()
        } else {
            stage.allowed_tools.join(",")
        };
        format!(
            "claude -p --model {} --allowed-tools {} (stage={})",
            stage.model, tools, stage.id
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FailurePolicy;
    use std::path::PathBuf;

    fn fake_stage() -> Stage {
        Stage {
            id: "spec".into(),
            dir: PathBuf::from("/tmp/stages/spec"),
            system_prompt: "sys".into(),
            user_prompt: "user".into(),
            model: "opus".into(),
            max_retries: 3,
            failure_policy: FailurePolicy::RetryThenRollback,
            allowed_tools: vec!["Read".into(), "Write".into()],
            disallowed_tools: vec![],
            permission_mode: None,
            max_budget_usd: None,
            required_artifacts: vec![],
            gate_script: None,
            loop_back: None,
        }
    }

    #[test]
    fn build_command_includes_core_args() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let cmd = runner.build_command(&fake_stage(), Path::new("/tmp/ws"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into()).collect();
        assert!(args.iter().any(|a| a == "-p"));
        assert!(args.iter().any(|a| a == "--output-format"));
        assert!(args.iter().any(|a| a == "stream-json"));
        assert!(args.iter().any(|a| a == "--verbose"));
        assert!(args.iter().any(|a| a == "--model"));
        assert!(args.iter().any(|a| a == "opus"));
        assert!(args.iter().any(|a| a == "--allowed-tools"));
        assert!(args.iter().any(|a| a == "Read,Write"));
        // user prompt MUST NOT appear as a positional arg (it goes via stdin).
        assert!(!args.iter().any(|a| a == "user"));
    }
}
