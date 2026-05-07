use crate::config::PipelineConfig;
use crate::error::{RalphError, Result};
use include_dir::{include_dir, Dir};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Starter pipeline + stages embedded at compile time. Source of truth for
/// the default pipeline — used both as the built-in pipeline (extracted to
/// a per-process tempdir at runtime) and as the scaffold for `evo init`.
static STARTER_STAGES: Dir = include_dir!("$CARGO_MANIFEST_DIR/stages");
pub(crate) static STARTER_PIPELINE: &str = include_str!("../pipeline.yaml");

/// Process-lifetime cache for the extracted built-in stages. Populated on
/// first call; subsequent calls reuse the same path. Keyed by package
/// version so a binary upgrade doesn't pick up stale extracted files
/// from a previous version's directory.
static EMBEDDED_STAGES_DIR: OnceLock<PathBuf> = OnceLock::new();

/// What to do when an extraction destination file already exists.
#[derive(Clone, Copy)]
enum WriteMode {
    /// Preserve existing files. Used by `seed()` so `evo init` never
    /// clobbers a user's customizations on re-run.
    SkipExisting,
    /// Always overwrite. Used by the built-in pipeline extraction so a
    /// rebuilt evo binary's edited stages aren't shadowed by a stale
    /// extraction left in `$TMPDIR/evo-embedded-<version>/` from before.
    Overwrite,
}

/// Write the embedded stages into a stable temp directory and return the
/// path to it. Idempotent — re-runs skip files that already exist (the
/// content is the same across invocations of one binary).
///
/// Stages must live on disk because gate scripts (`gate.sh`) are exec'd via
/// `bash <path>`. The location is OS temp + version, so multiple `evo`
/// processes share one extraction without polluting any user directory.
pub fn embedded_stages_root() -> Result<&'static Path> {
    if let Some(p) = EMBEDDED_STAGES_DIR.get() {
        return Ok(p.as_path());
    }
    // Per-user dir under tmp so concurrent invocations from one user share
    // the extraction (idempotent writes). Different users on a shared host
    // get different dirs to avoid permission conflicts on the first write.
    let user = std::env::var("USER").unwrap_or_else(|_| "shared".to_string());
    let dir = std::env::temp_dir().join(format!(
        "evo-embedded-{}-{}",
        env!("CARGO_PKG_VERSION"),
        user
    ));
    fs::create_dir_all(&dir).map_err(|e| RalphError::io(&dir, e))?;
    write_dir_recursive(
        &STARTER_STAGES,
        &dir.join("stages"),
        &mut SeedReport::default(),
        WriteMode::Overwrite,
    )?;
    let _ = EMBEDDED_STAGES_DIR.set(dir);
    Ok(EMBEDDED_STAGES_DIR.get().unwrap().as_path())
}

/// Build a `PipelineConfig` from the embedded `pipeline.yaml` with
/// `stages_dir` pointing at the extracted built-in stages. This is the
/// default pipeline that runs when the user hasn't provided a custom one.
pub fn load_embedded_pipeline() -> Result<PipelineConfig> {
    let mut cfg: PipelineConfig = serde_yaml::from_str(STARTER_PIPELINE)
        .map_err(|e| RalphError::yaml(PathBuf::from("<embedded>/pipeline.yaml"), e))?;
    cfg.stages_dir = embedded_stages_root()?.join("stages");
    Ok(cfg)
}

/// Write the embedded starter pipeline + stages into `cwd`. Used by
/// `evo init` to scaffold a customizable copy when the user opts into
/// pipeline customization. Skips files that already exist so re-running
/// is a no-op for existing customizations.
pub fn seed(cwd: &Path) -> Result<SeedReport> {
    let mut report = SeedReport::default();

    let pipeline_dest = cwd.join("pipeline.yaml");
    if !pipeline_dest.exists() {
        fs::write(&pipeline_dest, STARTER_PIPELINE)
            .map_err(|e| RalphError::io(&pipeline_dest, e))?;
        report.pipeline_created = true;
    }

    write_dir_recursive(
        &STARTER_STAGES,
        &cwd.join("stages"),
        &mut report,
        WriteMode::SkipExisting,
    )?;
    Ok(report)
}

fn write_dir_recursive(
    dir: &Dir,
    dest: &Path,
    report: &mut SeedReport,
    mode: WriteMode,
) -> Result<()> {
    fs::create_dir_all(dest).map_err(|e| RalphError::io(dest, e))?;
    for entry in dir.entries() {
        match entry {
            include_dir::DirEntry::Dir(sub) => {
                let sub_dest = dest.join(sub.path().file_name().unwrap());
                write_dir_recursive(sub, &sub_dest, report, mode)?;
            }
            include_dir::DirEntry::File(f) => {
                let file_dest = dest.join(f.path().file_name().unwrap());
                if file_dest.exists() && matches!(mode, WriteMode::SkipExisting) {
                    continue;
                }
                fs::write(&file_dest, f.contents()).map_err(|e| RalphError::io(&file_dest, e))?;
                // Preserve executable bit on shell scripts so gates can run.
                if file_dest.extension().map(|s| s == "sh").unwrap_or(false) {
                    set_executable(&file_dest)?;
                }
                report.stage_files_created += 1;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)
        .map_err(|e| RalphError::io(path, e))?
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).map_err(|e| RalphError::io(path, e))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

#[derive(Debug, Default)]
pub struct SeedReport {
    pub pipeline_created: bool,
    pub stage_files_created: usize,
}

impl SeedReport {
    pub fn anything_created(&self) -> bool {
        self.pipeline_created || self.stage_files_created > 0
    }
}
