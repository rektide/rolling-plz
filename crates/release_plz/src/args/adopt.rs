use std::path::{Path, PathBuf};

use super::manifest_command::ManifestCommand;

/// Adopt a Cargo workspace for rolling versioning.
///
/// Converts `version.workspace = true` to explicit per-crate versions, adds caret
/// `version` requirements to internal normal and build workspace path dependencies,
/// and creates a minimal `rolling-plz.toml` if no config file exists.
#[derive(clap::Parser, Debug)]
pub struct Adopt {
    /// Path to the Cargo.toml of the workspace or package to adopt.
    /// Defaults to Cargo.toml in the current directory.
    #[arg(long, alias = "project-manifest")]
    manifest_path: Option<PathBuf>,

    /// Preview planned changes without modifying or creating any files.
    #[arg(long)]
    pub dry_run: bool,

    /// Configure `git_only = true` in the generated `rolling-plz.toml`.
    #[arg(long)]
    pub git_only: bool,
}

impl ManifestCommand for Adopt {
    fn optional_manifest(&self) -> Option<&Path> {
        self.manifest_path.as_deref()
    }
}
