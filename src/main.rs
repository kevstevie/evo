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
#[command(name = "evo", version, about = "Pipeline-driven Claude Code harness")]
struct Cli {
    /// Path to a custom pipeline.yaml. Default: built-in pipeline; if a
    /// `./pipeline.yaml` exists in cwd that takes precedence over built-in.
    /// Use `evo init` to scaffold a customizable copy in cwd.
    #[arg(short, long)]
    pipeline: Option<PathBuf>,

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
    /// Scaffold a customizable copy of the built-in pipeline (pipeline.yaml +
    /// stages/) into the current directory. Existing files are not overwritten.
    /// After init, evo automatically uses the cwd files (override built-in).
    Init,
}

fn main() -> ExitCode {
    match real_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("evo: error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();

    // Init is a special case — no pipeline load needed.
    if matches!(cli.command, Command::Init) {
        return cmd_init();
    }

    let (cfg, source) = resolve_pipeline(cli.pipeline.as_deref())?;
    let stages = Stage::load_all(&cfg)?;

    match cli.command {
        Command::Init => unreachable!("handled above"),
        Command::Show => {
            println!("pipeline: {} ({})", cfg.name, source);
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
            let (run_id, outcome) = pipeline::run(RunInputs {
                pipeline: cfg,
                stages,
                source_repo: cli.repo,
                resume_run_id: None,
                requirement: req_text,
            })?;
            report_outcome(&run_id, &outcome);
            Ok(())
        }
        Command::Resume { run_id } => {
            let (run_id, outcome) = pipeline::run(RunInputs {
                pipeline: cfg,
                stages,
                source_repo: cli.repo,
                resume_run_id: Some(run_id),
                requirement: None,
            })?;
            report_outcome(&run_id, &outcome);
            Ok(())
        }
    }
}

/// Pipeline resolution priority — encodes the design that the built-in
/// pipeline is the default and customization is opt-in:
///   1. `--pipeline <path>` if given          (explicit override)
///   2. `./pipeline.yaml` if it exists        (post-`evo init` scaffolding)
///   3. embedded built-in pipeline            (default — no cwd files needed)
///
/// Returns the loaded config plus a short label naming the source, used by
/// `evo show` so the user can confirm which pipeline is active.
fn resolve_pipeline(explicit: Option<&Path>) -> Result<(PipelineConfig, String)> {
    if let Some(path) = explicit {
        return Ok((PipelineConfig::load(path)?, format!("from {}", path.display())));
    }
    let cwd_pipeline = Path::new("pipeline.yaml");
    if cwd_pipeline.exists() {
        return Ok((
            PipelineConfig::load(cwd_pipeline)?,
            "from ./pipeline.yaml".into(),
        ));
    }
    Ok((starter::load_embedded_pipeline()?, "built-in".into()))
}

fn cmd_init() -> Result<()> {
    let cwd = std::env::current_dir()
        .map_err(|e| ralphlike::RalphError::io(PathBuf::from("<cwd>"), e))?;
    let report = starter::seed(&cwd)?;
    if report.anything_created() {
        println!(
            "evo: scaffolded pipeline.yaml + {} stage files into {}",
            report.stage_files_created,
            cwd.display()
        );
        println!("Edit them to customize. evo will pick up these files automatically.");
    } else {
        println!("evo: nothing to do — pipeline.yaml and stages/ already present in {}",
            cwd.display());
    }
    Ok(())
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

fn report_outcome(run_id: &str, outcome: &pipeline::RunOutcome) {
    use pipeline::RunOutcome::*;
    match outcome {
        Completed => println!("evo: pipeline completed (run_id={run_id})"),
        Aborted(why) => eprintln!(
            "evo: aborted - {why}\nrun_id: {run_id} (resume: evo resume {run_id})"
        ),
        Escalated(why) => eprintln!(
            "evo: escalated to human - {why}\nrun_id: {run_id} (resume: evo resume {run_id})"
        ),
    }
}
