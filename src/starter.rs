use crate::error::{RalphError, Result};
use include_dir::{include_dir, Dir};
use std::fs;
use std::path::Path;

/// Starter pipeline + stages embedded at compile time. Used to seed a fresh
/// project directory so `evo run "..."` works with zero setup.
static STARTER_STAGES: Dir = include_dir!("$CARGO_MANIFEST_DIR/stages");
static STARTER_PIPELINE: &str = include_str!("../pipeline.yaml");

/// True when the cwd is missing both the pipeline file and the stages dir
/// — i.e. a virgin project that should be seeded.
pub fn needs_seed(cwd: &Path) -> bool {
    !cwd.join("pipeline.yaml").exists()
}

/// Write the embedded starter pipeline + stages into `cwd`. Skips any file
/// the user has already created so existing customizations aren't clobbered.
pub fn seed(cwd: &Path) -> Result<SeedReport> {
    let mut report = SeedReport::default();

    let pipeline_dest = cwd.join("pipeline.yaml");
    if !pipeline_dest.exists() {
        fs::write(&pipeline_dest, STARTER_PIPELINE)
            .map_err(|e| RalphError::io(&pipeline_dest, e))?;
        report.pipeline_created = true;
    }

    write_dir_recursive(&STARTER_STAGES, &cwd.join("stages"), &mut report)?;
    Ok(report)
}

fn write_dir_recursive(dir: &Dir, dest: &Path, report: &mut SeedReport) -> Result<()> {
    fs::create_dir_all(dest).map_err(|e| RalphError::io(dest, e))?;
    for entry in dir.entries() {
        match entry {
            include_dir::DirEntry::Dir(sub) => {
                let sub_dest = dest.join(sub.path().file_name().unwrap());
                write_dir_recursive(sub, &sub_dest, report)?;
            }
            include_dir::DirEntry::File(f) => {
                let file_dest = dest.join(f.path().file_name().unwrap());
                if file_dest.exists() {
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
