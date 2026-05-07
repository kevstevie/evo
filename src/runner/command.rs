use crate::error::{RalphError, Result};
use crate::io::read_text;
use crate::runner::prewarm::PrewarmedChild;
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
        mcp_override: Option<&Path>,
        prewarmed: Option<PrewarmedChild>,
    ) -> Result<RunOutcome> {
        let user_prompt = match extra_user_context {
            Some(extra) => format!("{}\n\n---\n\n{}", stage.user_prompt, extra),
            None => stage.user_prompt.clone(),
        };

        // If a prewarmed CLI is handed in, its launch flags (system_prompt,
        // tools, mcp_config, …) were baked at spawn time. We trust the
        // caller (orchestrator) to only pass a prewarm whose flags still
        // match this stage — in particular, the orchestrator must skip
        // prewarming any stage whose `inline_artifacts` may have changed.
        let (mut child, start) = match prewarmed {
            Some(p) => {
                debug_assert_eq!(
                    p.stage_id, stage.id,
                    "prewarmed stage_id must match invocation stage"
                );
                (p.child, p.started_at)
            }
            None => self.spawn_fresh(stage, workspace, mcp_override)?,
        };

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

    /// Spawn the claude CLI for `stage` without writing stdin. Bootstrap
    /// (Node startup, MCP handshake, hooks/skills load, system_prompt
    /// upload) runs to completion and the process then blocks waiting for
    /// the prompt on stdin — that "warm but waiting" state is what the
    /// orchestrator's prewarm scheduler exploits to hide bootstrap behind
    /// the previous stage's invocation.
    ///
    /// The returned `PrewarmedChild` is consumed by `invoke(.., Some(p))`,
    /// which writes the prompt and finishes the conversation as normal.
    pub fn prewarm_spawn(
        &self,
        stage: &Stage,
        workspace: &Path,
        mcp_override: Option<&Path>,
    ) -> Result<PrewarmedChild> {
        let (child, started_at) = self.spawn_fresh(stage, workspace, mcp_override)?;
        Ok(PrewarmedChild {
            child,
            stage_id: stage.id.clone(),
            started_at,
        })
    }

    /// Build the launch Command, configure stdio pipes, and spawn. Shared
    /// by `invoke` (no prewarm) and `prewarm_spawn` so the launch flags are
    /// guaranteed identical between them.
    fn spawn_fresh(
        &self,
        stage: &Stage,
        workspace: &Path,
        mcp_override: Option<&Path>,
    ) -> Result<(std::process::Child, Instant)> {
        let system_prompt =
            splice_inline_artifacts(&stage.system_prompt, &stage.inline_artifacts, workspace)?;
        let mut cmd = self.build_command(stage, &system_prompt, workspace, mcp_override);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        let started_at = Instant::now();
        let child = cmd.spawn().map_err(|e| RalphError::Subprocess {
            cmd: format!("{} (claude)", self.binary.display()),
            code: -1,
            stderr: format!("spawn failed: {e}"),
        })?;
        Ok((child, started_at))
    }

    /// Build the `Command` without spawning. Pure construction; the caller
    /// pipes the user prompt via stdin (avoids `--allowed-tools <tools...>`
    /// swallowing a positional arg). `system_prompt` is taken explicitly
    /// because `invoke` may splice inline artifact content into it before
    /// the call — the stage's static prompt isn't always what reaches claude.
    /// `mcp_override`, when `Some`, replaces `stage.mcp_config` and adds
    /// `--strict-mcp-config` so the user's global MCP servers don't bleed in.
    pub fn build_command(
        &self,
        stage: &Stage,
        system_prompt: &str,
        workspace: &Path,
        mcp_override: Option<&Path>,
    ) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.current_dir(workspace);

        cmd.arg("-p");
        cmd.args(["--output-format", "stream-json"]);
        cmd.arg("--verbose");
        cmd.args(["--model", &stage.model]);
        cmd.args(["--system-prompt", system_prompt]);

        // Sort tools deterministically so the command-line prefix is
        // byte-stable across runs and retries — every byte that varies is a
        // prompt-cache miss, even though the tool *set* is identical.
        if !stage.allowed_tools.is_empty() {
            cmd.arg("--allowed-tools")
                .arg(sorted_csv(&stage.allowed_tools));
        }
        if !stage.disallowed_tools.is_empty() {
            cmd.arg("--disallowed-tools")
                .arg(sorted_csv(&stage.disallowed_tools));
        }
        if let Some(mode) = &stage.permission_mode {
            cmd.args(["--permission-mode", mode]);
        }
        // Pool override takes precedence: when the run's MCP pool is active
        // we must use *its* config (and disable the user's global MCP) so
        // every stage hits the same warm daemons. Falls back to per-stage
        // mcp_config, then to claude's default discovery, when no pool.
        if let Some(pool_cfg) = mcp_override {
            cmd.arg("--strict-mcp-config");
            cmd.arg("--mcp-config").arg(pool_cfg);
        } else if let Some(stage_cfg) = &stage.mcp_config {
            cmd.arg("--mcp-config").arg(stage_cfg);
        }
        cmd
    }

    /// Short, log-friendly preview of the command that would be run.
    pub fn preview(&self, stage: &Stage) -> String {
        let tools = if stage.allowed_tools.is_empty() {
            "default".to_string()
        } else {
            sorted_csv(&stage.allowed_tools)
        };
        format!(
            "claude -p --model {} --allowed-tools {} (stage={})",
            stage.model, tools, stage.id
        )
    }
}

fn sorted_csv(items: &[String]) -> String {
    let mut v: Vec<&str> = items.iter().map(String::as_str).collect();
    v.sort_unstable();
    v.join(",")
}

/// Append the contents of each `inline_artifacts` path (resolved against
/// `workspace`) to `base`, with stable delimiters. Stage authors opt into this
/// for files the model needs to *reason over* rather than discover (e.g.
/// review reading plan + implement_log) — by inlining we save round-trip Read
/// tool calls and keep the same bytes in the system-prompt prefix across
/// retries, which the prompt cache can amortize.
///
/// Missing files fail the stage. The whole point is "this stage *requires*
/// these artifacts to reason"; silently dropping them would lie to the model.
fn splice_inline_artifacts(
    base: &str,
    artifacts: &[PathBuf],
    workspace: &Path,
) -> Result<String> {
    if artifacts.is_empty() {
        return Ok(base.to_string());
    }
    let mut out = String::with_capacity(base.len() + 1024);
    out.push_str(base);
    out.push_str("\n\n---\n\n# Inline artifacts\n");
    for rel in artifacts {
        let abs = workspace.join(rel);
        let body = read_text(&abs)?;
        out.push_str(&format!("\n## {}\n\n", rel.display()));
        out.push_str(&body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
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
            required_artifacts: vec![],
            inline_artifacts: vec![],
            gate_script: None,
            mcp_config: None,
            loop_back: None,
        }
    }

    fn stage_with_tools(allowed: Vec<&str>, disallowed: Vec<&str>) -> Stage {
        let mut s = fake_stage();
        s.allowed_tools = allowed.into_iter().map(String::from).collect();
        s.disallowed_tools = disallowed.into_iter().map(String::from).collect();
        s
    }

    fn args_of(cmd: &Command) -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into()).collect()
    }

    #[test]
    fn build_command_includes_core_args() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let stage = fake_stage();
        let cmd = runner.build_command(&stage, &stage.system_prompt, Path::new("/tmp/ws"), None);
        let args = args_of(&cmd);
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

    #[test]
    fn allowed_tools_are_sorted_for_cache_stability() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let s_a = stage_with_tools(vec!["Write", "Read", "Bash", "Edit"], vec![]);
        let s_b = stage_with_tools(vec!["Edit", "Bash", "Write", "Read"], vec![]);
        // Same set, different order → should produce byte-identical command.
        let a = runner.build_command(&s_a, &s_a.system_prompt, Path::new("/tmp/ws"), None);
        let b = runner.build_command(&s_b, &s_b.system_prompt, Path::new("/tmp/ws"), None);
        assert_eq!(args_of(&a), args_of(&b));
        // And the actual order is alphabetical.
        let args = args_of(&a);
        let idx = args.iter().position(|a| a == "--allowed-tools").unwrap();
        assert_eq!(args[idx + 1], "Bash,Edit,Read,Write");
    }

    #[test]
    fn disallowed_tools_are_sorted_for_cache_stability() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let s = stage_with_tools(vec![], vec!["Write", "Bash"]);
        let cmd = runner.build_command(&s, &s.system_prompt, Path::new("/tmp/ws"), None);
        let args = args_of(&cmd);
        let idx = args.iter().position(|a| a == "--disallowed-tools").unwrap();
        assert_eq!(args[idx + 1], "Bash,Write");
    }

    #[test]
    fn splice_inline_artifacts_passthrough_when_empty() {
        let out =
            splice_inline_artifacts("BASE", &[], Path::new("/nowhere")).unwrap();
        assert_eq!(out, "BASE");
    }

    #[test]
    fn splice_inline_artifacts_appends_each_file() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        std::fs::create_dir_all(ws.join("artifacts")).unwrap();
        std::fs::write(ws.join("artifacts/plan.md"), "PLAN BODY").unwrap();
        std::fs::write(ws.join("artifacts/req.md"), "REQ BODY\n").unwrap();

        let out = splice_inline_artifacts(
            "BASE",
            &[
                PathBuf::from("artifacts/plan.md"),
                PathBuf::from("artifacts/req.md"),
            ],
            ws,
        )
        .unwrap();

        assert!(out.starts_with("BASE\n\n---\n\n# Inline artifacts\n"));
        assert!(out.contains("## artifacts/plan.md"));
        assert!(out.contains("PLAN BODY"));
        assert!(out.contains("## artifacts/req.md"));
        assert!(out.contains("REQ BODY"));
    }

    #[test]
    fn splice_inline_artifacts_errors_on_missing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let err = splice_inline_artifacts(
            "BASE",
            &[PathBuf::from("artifacts/missing.md")],
            tmp.path(),
        )
        .unwrap_err();
        // Stage authors opted in; missing artifact is a stage error, not a
        // silent no-op — the model would otherwise reason on absent context.
        assert!(matches!(err, RalphError::Io { .. }), "unexpected: {err}");
    }

    #[test]
    fn mcp_override_takes_precedence_and_adds_strict_flag() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let mut stage = fake_stage();
        // Stage has its own config — should be ignored when override present.
        stage.mcp_config = Some(PathBuf::from("/per-stage.json"));
        let pool_path = PathBuf::from("/run/.evo/mcp-config.json");
        let cmd = runner.build_command(
            &stage,
            &stage.system_prompt,
            Path::new("/tmp/ws"),
            Some(&pool_path),
        );
        let args = args_of(&cmd);
        // Override wired in:
        let idx = args.iter().position(|a| a == "--mcp-config").unwrap();
        assert_eq!(args[idx + 1], "/run/.evo/mcp-config.json");
        // And strict mode is set so user-global MCP is ignored:
        assert!(args.iter().any(|a| a == "--strict-mcp-config"));
        // Stage-level config did NOT appear:
        assert!(!args.iter().any(|a| a == "/per-stage.json"));
    }

    #[test]
    fn no_strict_flag_without_override() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let stage = fake_stage();
        let cmd = runner.build_command(&stage, &stage.system_prompt, Path::new("/tmp/ws"), None);
        let args = args_of(&cmd);
        // Without an override we must NOT impose strict mode — the user's
        // global MCP config is the implicit default.
        assert!(!args.iter().any(|a| a == "--strict-mcp-config"));
    }

    #[test]
    fn mcp_config_flag_omitted_when_none() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let stage = fake_stage();
        let cmd = runner.build_command(&stage, &stage.system_prompt, Path::new("/tmp/ws"), None);
        let args = args_of(&cmd);
        assert!(!args.iter().any(|a| a == "--mcp-config"));
    }

    #[test]
    fn mcp_config_flag_passed_when_some() {
        let runner = ClaudeRunner {
            binary: PathBuf::from("/usr/bin/claude"),
        };
        let mut stage = fake_stage();
        stage.mcp_config = Some(PathBuf::from("/tmp/mcp.json"));
        let cmd = runner.build_command(&stage, &stage.system_prompt, Path::new("/tmp/ws"), None);
        let args = args_of(&cmd);
        let idx = args.iter().position(|a| a == "--mcp-config").unwrap();
        assert_eq!(args[idx + 1], "/tmp/mcp.json");
    }

    /// End-to-end prewarm path: a fake `claude` binary that consumes stdin
    /// and emits a single stream-json `result` event. Verifies that the
    /// `prewarm_spawn → invoke(Some(prewarmed))` flow:
    ///   1. spawns a child while leaving stdin open (PrewarmedChild::is_alive)
    ///   2. invoke writes the prompt, the child completes, and we capture
    ///      the result text from stream::pump.
    /// The fake shell script avoids depending on a real claude CLI / API.
    #[test]
    fn prewarm_spawn_then_invoke_completes_via_held_stdin() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("fake-claude.sh");
        std::fs::write(
            &fake,
            r#"#!/usr/bin/env bash
# Drain stdin (mirrors claude consuming the user prompt), then emit a
# single valid stream-json result line and exit. No JSON before the
# result — keeps the script trivial; stream::pump only needs the
# terminating result event to populate `final_text`.
cat > /dev/null
echo '{"type":"result","subtype":"success","is_error":false,"result":"prewarmed-ok"}'
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&fake).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&fake, p).unwrap();
        }

        let runner = ClaudeRunner { binary: fake };
        let mut stage = fake_stage();
        // model/tools must be valid bash args; allowed_tools default fine.
        stage.system_prompt = "SYS".into();
        stage.user_prompt = "USR".into();
        stage.permission_mode = None;

        // Step 1: prewarm. Child should exist and not yet be reaped.
        let mut prewarmed = runner
            .prewarm_spawn(&stage, tmp.path(), None)
            .expect("prewarm_spawn");
        assert_eq!(prewarmed.stage_id, "spec");
        assert!(prewarmed.is_alive(), "prewarm should be alive while stdin held open");

        // Step 2: hand the prewarm to invoke. It writes USR to stdin (closing
        // the pipe), our fake echoes a result event, child exits 0.
        let outcome = runner
            .invoke(&stage, tmp.path(), None, None, Some(prewarmed))
            .expect("invoke with prewarm");
        assert!(outcome.success(), "exit_code={}", outcome.exit_code);
        assert!(
            outcome.stdout.contains("prewarmed-ok"),
            "expected result text in stdout, got: {:?}",
            outcome.stdout
        );
    }

    #[test]
    fn splice_inline_artifacts_is_byte_stable_across_calls() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        std::fs::create_dir_all(ws.join("artifacts")).unwrap();
        std::fs::write(ws.join("artifacts/plan.md"), "PLAN").unwrap();

        let a = splice_inline_artifacts(
            "BASE",
            &[PathBuf::from("artifacts/plan.md")],
            ws,
        )
        .unwrap();
        let b = splice_inline_artifacts(
            "BASE",
            &[PathBuf::from("artifacts/plan.md")],
            ws,
        )
        .unwrap();
        // Byte-identical → same prompt-cache key on retry within TTL.
        assert_eq!(a, b);
    }
}
