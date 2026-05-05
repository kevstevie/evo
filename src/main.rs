use clap::{Parser, Subcommand};
use ralphlike::config::PipelineConfig;
use ralphlike::io::read_text;
use ralphlike::pipeline::{self, RunInputs};
use ralphlike::stage::Stage;
use ralphlike::Result;
use std::path::PathBuf;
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
    Run {
        /// Path to a markdown file containing the initial requirement.
        #[arg(long)]
        requirement_file: Option<PathBuf>,
        /// Inline requirement text (overrides --requirement-file).
        #[arg(long)]
        requirement: Option<String>,
    },
    /// Resume an existing run by id.
    Resume {
        run_id: String,
    },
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
    if let Some(text) = inline {
        return Ok(Some(text));
    }
    if let Some(path) = file {
        return Ok(Some(read_text(&path)?));
    }
    Ok(None)
}

fn report_outcome(outcome: &pipeline::RunOutcome) {
    use pipeline::RunOutcome::*;
    match outcome {
        Completed => println!("ralphlike: pipeline completed"),
        Aborted(why) => eprintln!("ralphlike: aborted — {why}"),
        Escalated(why) => eprintln!("ralphlike: escalated to human — {why}"),
    }
}
