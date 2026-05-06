use super::transition::{decide_after_failure, decide_after_pass, FailureAction, LoopAction};
use crate::config::PipelineConfig;
use crate::error::{RalphError, Result};
use crate::gate;
use crate::io::write_text_creating_parents;
use crate::runner::ClaudeRunner;
use crate::stage::Stage;
use crate::state::feedback::{self, FeedbackEntry};
use crate::state::{RunState, StageStatus, StateStore};
use crate::trace::{TraceEvent, Tracer};
use crate::worktree::RunWorktree;
use chrono::Utc;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// How many prior failures to surface back to the model on each retry.
/// Cap exists to keep the prompt bounded if a stage thrashes.
const FEEDBACK_LIMIT: usize = 5;

/// Stop the run when the last K failures share the same signature — the
/// model is clearly stuck (gate misdiagnosis or environmental issue rather
/// than something the model can fix). K=2 means "second identical failure
/// in a row halts retry/rollback".
const REPETITION_HALT_K: usize = 2;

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
    let branch = format!("evo/{}", state.run_id);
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
        run_dir: run_dir.clone(),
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

    // Preserve the worktree on every outcome — failed and escalated runs need
    // their workspace intact so a human can inspect feedback and `evo resume`.
    // Operators prune worktrees explicitly (see `evo prune`-equivalent flows).
    if let Some(wt) = worktree.as_mut() {
        wt.keep();
    }

    // On a clean Completed run, fold the worktree's commits back into the
    // source repo's current branch. Conflicts roll back to a clean main and
    // surface as a warning; the worktree stays intact for human inspection.
    if matches!(outcome, RunOutcome::Completed) {
        if let Some(wt) = worktree.as_ref() {
            if let Err(e) = wt.merge_into_source() {
                eprintln!("evo: warning: auto-merge skipped — {e}");
            }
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
    run_dir: PathBuf,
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

        let extra_ctx = build_retry_context(&ctx.run_dir, &stage.id)?;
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
            let next_index = decide_next_index_after_pass(ctx, stage)?;
            let rec = ctx.state.record_mut(&stage.id);
            rec.status = StageStatus::Completed;
            rec.last_completed_at = Some(Utc::now());
            rec.last_error = None;
            rec.loop_iteration += 1;
            ctx.state.current_stage_index = next_index;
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

/// After a passing gate, decide whether the orchestrator advances to the next
/// stage or jumps back to a `loop_back` partner. When jumping back, partner
/// and self attempt counters are reset so each iteration gets a fresh retry
/// budget. `loop_iteration` is *not* reset on self — it's how termination is
/// counted.
fn decide_next_index_after_pass(ctx: &mut RunContext<'_>, stage: &Stage) -> Result<usize> {
    let next_default = ctx.state.current_stage_index + 1;
    let Some(lb) = stage.loop_back.as_ref() else {
        return Ok(next_default);
    };

    // The current loop_iteration is the count of *prior* completions; this
    // gate pass will become iteration `prior + 1`.
    let prior = ctx.state.record_mut(&stage.id).loop_iteration;
    if matches!(decide_after_pass(prior, lb.max_iterations), LoopAction::Advance) {
        return Ok(next_default);
    }

    let target_idx = ctx
        .stages
        .iter()
        .position(|s| s.id == lb.to)
        .ok_or_else(|| {
            RalphError::Config(format!(
                "stage '{}' loop_back target '{}' not found in pipeline",
                stage.id, lb.to
            ))
        })?;

    {
        let partner = ctx.state.record_mut(&lb.to);
        partner.attempts = 0;
        partner.status = StageStatus::Pending;
        partner.last_error = None;
    }
    {
        let self_rec = ctx.state.record_mut(&stage.id);
        self_rec.attempts = 0;
    }
    Ok(target_idx)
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
    let context = feedback::diagnose_failure(&ctx.workspace, error);
    feedback::append(
        &ctx.run_dir,
        &stage.id,
        &FeedbackEntry {
            attempt,
            reason: error.to_string(),
            at: Utc::now(),
            context,
        },
    )?;
    let stage_ids: Vec<&str> = ctx.stages.iter().map(|s| s.id.as_str()).collect();
    feedback::rewrite_workspace_lessons(&ctx.workspace, &ctx.run_dir, &stage_ids)?;

    if feedback::last_k_share_signature(&ctx.run_dir, &stage.id, REPETITION_HALT_K)? {
        let reason = format!(
            "stage '{}' failed {} attempts in a row with the same signature — \
             likely a gate misdiagnosis or environmental issue, not a model error. \
             Inspect runs/<id>/feedback/{}.jsonl and resume after fixing.",
            stage.id, REPETITION_HALT_K, stage.id
        );
        ctx.tracer.emit(TraceEvent::Escalation {
            stage: stage.id.clone(),
            reason: reason.clone(),
            at: Utc::now(),
        })?;
        return Ok(ControlFlow::Break(RunOutcome::Escalated(reason)));
    }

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

/// Read the on-disk feedback ledger for this stage and format it as a block
/// to append to the user prompt. Returns `Ok(None)` when there are no prior
/// failures (e.g. first attempt of a fresh run, or a stage that has never
/// failed). The ledger persists across rollbacks, so a stage re-entered
/// from below still sees its prior failure modes.
fn build_retry_context(run_dir: &Path, stage_id: &str) -> Result<Option<String>> {
    let entries = feedback::read_recent(run_dir, stage_id, FEEDBACK_LIMIT)?;
    if entries.is_empty() {
        return Ok(None);
    }
    let mut s = String::from(
        "[Retry context — prior gate failures in this stage, oldest first]\n",
    );
    for e in &entries {
        s.push_str(&format!("- attempt {}: {}\n", e.attempt, e.reason));
    }
    s.push_str("\nAddress each before producing output. Do not repeat the same mistake.");
    Ok(Some(s))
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
