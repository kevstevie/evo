use super::transition::{decide_after_failure, FailureAction};
use crate::config::PipelineConfig;
use crate::error::{RalphError, Result};
use crate::gate;
use crate::io::write_text_creating_parents;
use crate::runner::ClaudeRunner;
use crate::stage::Stage;
use crate::state::{RunState, StageStatus, StateStore};
use crate::trace::{TraceEvent, Tracer};
use crate::worktree::RunWorktree;
use chrono::Utc;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::Instant;

pub struct RunInputs {
    pub pipeline: PipelineConfig,
    pub stages: Vec<Stage>,
    pub source_repo: PathBuf,
    pub resume_run_id: Option<String>,
    pub requirement: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Completed,
    Aborted(String),
    Escalated(String),
}

/// Drive the pipeline to completion.
pub fn run(inputs: RunInputs) -> Result<RunOutcome> {
    let RunInputs {
        pipeline,
        stages,
        source_repo,
        resume_run_id,
        requirement,
    } = inputs;

    let resuming = resume_run_id.is_some();
    let (mut state, run_dir) = init_run_state(&pipeline, resume_run_id)?;
    let state_store = StateStore::new(run_dir.join("state.json"));
    let tracer = Tracer::open(run_dir.join("trace.jsonl"))?;

    let workspace = run_dir.join("workspace");
    let branch = format!("ralphlike/{}", state.run_id);
    let mut worktree = if resuming {
        None
    } else {
        Some(RunWorktree::create(&source_repo, workspace.clone(), branch)?)
    };

    if let Some(req) = requirement {
        write_text_creating_parents(&workspace.join("artifacts/requirement_input.md"), &req)?;
    }

    tracer.emit(TraceEvent::RunStarted {
        run_id: state.run_id.clone(),
        pipeline: pipeline.name.clone(),
        at: Utc::now(),
    })?;

    let runner = ClaudeRunner::discover()?;
    let mut ctx = RunContext {
        stages: &stages,
        runner: &runner,
        workspace: workspace.clone(),
        state: &mut state,
        store: &state_store,
        tracer: &tracer,
    };
    let outcome = run_loop(&mut ctx)?;

    tracer.emit(TraceEvent::RunFinished {
        run_id: state.run_id.clone(),
        success: matches!(outcome, RunOutcome::Completed),
        at: Utc::now(),
    })?;

    state.finished = true;
    state.touch();
    state_store.save(&state)?;

    if matches!(outcome, RunOutcome::Completed) {
        if let Some(wt) = worktree.as_mut() {
            wt.keep();
        }
    }

    Ok(outcome)
}

fn init_run_state(
    cfg: &PipelineConfig,
    resume: Option<String>,
) -> Result<(RunState, PathBuf)> {
    if let Some(run_id) = resume {
        let run_dir = cfg.runs_dir.join(&run_id);
        let store = StateStore::new(run_dir.join("state.json"));
        let state = store
            .load()?
            .ok_or_else(|| RalphError::Config(format!("no state found for run_id {run_id}")))?;
        Ok((state, run_dir))
    } else {
        let state = RunState::new(&cfg.name);
        let run_dir = cfg.runs_dir.join(&state.run_id);
        std::fs::create_dir_all(&run_dir).map_err(|e| RalphError::io(&run_dir, e))?;
        Ok((state, run_dir))
    }
}

struct RunContext<'a> {
    stages: &'a [Stage],
    runner: &'a ClaudeRunner,
    workspace: PathBuf,
    state: &'a mut RunState,
    store: &'a StateStore,
    tracer: &'a Tracer,
}

fn run_loop(ctx: &mut RunContext<'_>) -> Result<RunOutcome> {
    while ctx.state.current_stage_index < ctx.stages.len() {
        let stage = &ctx.stages[ctx.state.current_stage_index];

        let attempt = {
            let rec = ctx.state.record_mut(&stage.id);
            rec.attempts += 1;
            rec.status = StageStatus::Running;
            rec.last_started_at = Some(Utc::now());
            rec.attempts
        };
        ctx.state.touch();
        ctx.store.save(ctx.state)?;

        ctx.tracer.emit(TraceEvent::StageStarted {
            stage: stage.id.clone(),
            attempt,
            at: Utc::now(),
        })?;

        let started = Instant::now();
        ctx.tracer.emit(TraceEvent::ClaudeInvoked {
            stage: stage.id.clone(),
            attempt,
            model: stage.model.clone(),
            cmd_preview: ctx.runner.preview(stage),
            at: Utc::now(),
        })?;

        let extra_ctx = build_retry_context(ctx.state, &stage.id);
        let invocation = ctx.runner.invoke(stage, &ctx.workspace, extra_ctx.as_deref())?;

        if !invocation.success() {
            let err = format!("claude exited {} (stderr streamed live)", invocation.exit_code);
            if let ControlFlow::Break(outcome) = handle_failure(ctx, stage, attempt, &err)? {
                return Ok(outcome);
            }
            continue;
        }

        let gate_report = gate::check(stage, &ctx.workspace)?;
        ctx.tracer.emit(TraceEvent::GateChecked {
            stage: stage.id.clone(),
            attempt,
            passed: gate_report.passed,
            reason: gate_report.reason.clone(),
            at: Utc::now(),
        })?;

        if gate_report.passed {
            let rec = ctx.state.record_mut(&stage.id);
            rec.status = StageStatus::Completed;
            rec.last_completed_at = Some(Utc::now());
            rec.last_error = None;
            ctx.state.current_stage_index += 1;
            ctx.state.touch();
            ctx.store.save(ctx.state)?;
            ctx.tracer.emit(TraceEvent::StageFinished {
                stage: stage.id.clone(),
                attempt,
                success: true,
                duration_ms: started.elapsed().as_millis(),
                at: Utc::now(),
            })?;
        } else {
            let reason = gate_report
                .reason
                .unwrap_or_else(|| "unspecified gate failure".into());
            if let ControlFlow::Break(outcome) = handle_failure(ctx, stage, attempt, &reason)? {
                return Ok(outcome);
            }
        }
    }
    Ok(RunOutcome::Completed)
}

/// Record the failure, decide next action per policy, and either continue
/// (Retry / Rollback) or break out of the loop (Abort / Escalate).
fn handle_failure(
    ctx: &mut RunContext<'_>,
    stage: &Stage,
    attempt: u32,
    error: &str,
) -> Result<ControlFlow<RunOutcome>> {
    {
        let rec = ctx.state.record_mut(&stage.id);
        rec.status = StageStatus::Failed;
        rec.last_error = Some(error.to_string());
    }
    ctx.state.touch();
    ctx.store.save(ctx.state)?;
    ctx.tracer.emit(TraceEvent::StageFailed {
        stage: stage.id.clone(),
        attempt,
        error: error.to_string(),
        at: Utc::now(),
    })?;

    match decide_after_failure(attempt, stage.max_retries, stage.failure_policy) {
        FailureAction::Retry => Ok(ControlFlow::Continue(())),
        FailureAction::Rollback => {
            if !rollback(ctx, &stage.id)? {
                return Ok(ControlFlow::Break(RunOutcome::Aborted(format!(
                    "rollback exhausted from '{}'",
                    stage.id
                ))));
            }
            ctx.store.save(ctx.state)?;
            Ok(ControlFlow::Continue(()))
        }
        FailureAction::Abort => Ok(ControlFlow::Break(RunOutcome::Aborted(error.to_string()))),
        FailureAction::Escalate => {
            ctx.tracer.emit(TraceEvent::Escalation {
                stage: stage.id.clone(),
                reason: error.to_string(),
                at: Utc::now(),
            })?;
            Ok(ControlFlow::Break(RunOutcome::Escalated(error.to_string())))
        }
    }
}

fn build_retry_context(state: &RunState, stage_id: &str) -> Option<String> {
    let rec = state.stages.get(stage_id)?;
    if rec.attempts <= 1 {
        return None;
    }
    let err = rec.last_error.as_ref()?;
    Some(format!(
        "[Retry context — attempt {} of this stage]\nPrevious failure:\n{err}",
        rec.attempts
    ))
}

fn rollback(ctx: &mut RunContext<'_>, from_id: &str) -> Result<bool> {
    if ctx.state.current_stage_index == 0 {
        return Ok(false);
    }
    ctx.state.current_stage_index -= 1;
    ctx.state.touch();

    {
        let from_rec = ctx.state.record_mut(from_id);
        from_rec.status = StageStatus::RolledBack;
        from_rec.attempts = 0;
        from_rec.last_error = None;
    }

    let to_id = ctx.stages[ctx.state.current_stage_index].id.clone();
    {
        let to_rec = ctx.state.record_mut(&to_id);
        to_rec.status = StageStatus::Pending;
        to_rec.attempts = 0;
        to_rec.last_error = None;
        to_rec.last_completed_at = None;
    }

    ctx.tracer.emit(TraceEvent::Rollback {
        from: from_id.to_string(),
        to: to_id,
        at: Utc::now(),
    })?;
    Ok(true)
}
