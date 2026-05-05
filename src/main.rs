use clap::{Parser, Subcommand};
use ralphlike::config::PipelineConfig;
use ralphlike::io::read_text;
use ralphlike::pipeline::{self, RunInputs};
use ralphlike::stage::Stage;
use ralphlike::starter;
use ralphlike::Result;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(name = "ralphlike", version, about = "Pipeline-driven Claude Code harness")]
struct Cli {
    /// Path to pipeline.yaml.
    #[arg(short, long, default_value = "pipeline.yaml")]
    pipeline: PathBuf,

    /// Source git repo to branch a worktree from.
    #[arg(short, long, default_value = ".")]
    repo: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Start a new pipeline run.
    ///
    /// Requirement input priority: --requirement-file > positional > stdin (when piped).
    Run {
        /// Inline requirement text (positional). Quote multi-word input.
        requirement: Option<String>,
        /// Path to a markdown file containing the initial requirement.
        /// Overrides the positional/stdin input.
        #[arg(long, short = 'f')]
        requirement_file: Option<PathBuf>,
    },
    /// Resume an existing run by id.
    Resume { run_id: String },
    /// Print the resolved pipeline (config + stages) and exit.
    Show,
}

fn main() -> ExitCode {
    match real_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ralphlike: error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();
    seed_if_missing(&cli.pipeline)?;
    let cfg = PipelineConfig::load(&cli.pipeline)?;
    let stages = Stage::load_all(&cfg)?;

    match cli.command {
        Command::Show => {
            println!("pipeline: {}", cfg.name);
            println!("stages ({}):", stages.len());
            for (i, s) in stages.iter().enumerate() {
                println!(
                    "  {:>2}. {:<14} model={:<8} retries={} policy={:?} tools={}",
                    i + 1,
                    s.id,
                    s.model,
                    s.max_retries,
                    s.failure_policy,
                    if s.allowed_tools.is_empty() {
                        "default".into()
                    } else {
                        s.allowed_tools.join(",")
                    }
                );
            }
            Ok(())
        }
        Command::Run {
            requirement_file,
            requirement,
        } => {
            let req_text = resolve_requirement(requirement, requirement_file)?;
            let outcome = pipeline::run(RunInputs {
                pipeline: cfg,
                stages,
                source_repo: cli.repo,
                resume_run_id: None,
                requirement: req_text,
            })?;
            report_outcome(&outcome);
            Ok(())
        }
        Command::Resume { run_id } => {
            let outcome = pipeline::run(RunInputs {
                pipeline: cfg,
                stages,
                source_repo: cli.repo,
                resume_run_id: Some(run_id),
                requirement: None,
            })?;
            report_outcome(&outcome);
            Ok(())
        }
    }
}

fn resolve_requirement(
    inline: Option<String>,
    file: Option<PathBuf>,
) -> Result<Option<String>> {
    if let Some(path) = file {
        return Ok(Some(read_text(&path)?));
    }
    if let Some(text) = inline {
        return Ok(Some(text));
    }
    read_stdin_if_piped()
}

/// If the pipeline path the user gave us is the default `./pipeline.yaml`
/// AND that file is missing, drop the embedded starter (pipeline.yaml +
/// stages/) into the cwd so first-time use just works. We only seed when
/// the path is a relative `pipeline.yaml` so an explicit `--pipeline /abs/path`
/// failing still surfaces as an error rather than silently writing to cwd.
fn seed_if_missing(pipeline_path: &Path) -> Result<()> {
    let is_default = pipeline_path == Path::new("pipeline.yaml");
    if !is_default || pipeline_path.exists() {
        return Ok(());
    }
    let cwd = std::env::current_dir()
        .map_err(|e| ralphlike::RalphError::io(PathBuf::from("<cwd>"), e))?;
    if !starter::needs_seed(&cwd) {
        return Ok(());
    }
    let report = starter::seed(&cwd)?;
    if report.anything_created() {
        eprintln!(
            "evo: seeded starter into {} (pipeline.yaml + {} stage files). \
             Edit them to customize.",
            cwd.display(),
            report.stage_files_created
        );
    }
    Ok(())
}

/// Read all of stdin when it isn't a TTY (i.e. something is piped in).
/// Returns `None` when run interactively so the user isn't blocked waiting
/// for keyboard input they didn't intend to provide.
fn read_stdin_if_piped() -> Result<Option<String>> {
    use std::io::{self, IsTerminal, Read};
    if io::stdin().is_terminal() {
        return Ok(None);
    }
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| ralphlike::RalphError::io(PathBuf::from("<stdin>"), e))?;
    if buf.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(buf))
    }
}

fn report_outcome(outcome: &pipeline::RunOutcome) {
    use pipeline::RunOutcome::*;
    match outcome {
        Completed => println!("ralphlike: pipeline completed"),
        Aborted(why) => eprintln!("ralphlike: aborted — {why}"),
        Escalated(why) => eprintln!("ralphlike: escalated to human — {why}"),
    }
}
