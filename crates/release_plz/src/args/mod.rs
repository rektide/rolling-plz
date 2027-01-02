mod adopt;
pub(crate) mod config_path;
mod generate_completions;
mod git_forge;
mod init;
pub(crate) mod manifest_command;
mod release;
mod release_pr;
pub(crate) mod repo_command;
mod set_version;
mod update;

use adopt::Adopt;
use anyhow::bail;
use clap::{
    ValueEnum,
    builder::{Styles, styling::AnsiColor},
};
use init::Init;
use set_version::SetVersion;
use tracing::level_filters::LevelFilter;

use self::{
    generate_completions::GenerateCompletions, release::Release, release_pr::ReleasePr,
    update::Update,
};

const MAIN_COLOR: AnsiColor = AnsiColor::Red;
const SECONDARY_COLOR: AnsiColor = AnsiColor::Yellow;
const HELP_STYLES: Styles = Styles::styled()
    .header(MAIN_COLOR.on_default().bold())
    .usage(MAIN_COLOR.on_default().bold())
    .placeholder(SECONDARY_COLOR.on_default())
    .literal(SECONDARY_COLOR.on_default());

/// Automate Rust workspace releases with rolling-plz, a fork of release-plz.
///
/// Rolling versioning is enabled by default: crates share one version sequence and only
/// changed crates and their dependents take the new version. Use `rolling-plz adopt` to
/// migrate a workspace using `version.workspace = true`.
///
/// See <https://github.com/rektide/rolling-plz> for more information.
#[derive(clap::Parser, Debug)]
#[command(version, author, styles = HELP_STYLES)]
pub struct CliArgs {
    #[command(subcommand)]
    pub command: Command,
    /// Print source location and additional information in logs.
    ///
    /// If this option is unspecified, logs are printed at the INFO level without verbosity.
    /// `-v` adds verbosity to logs.
    /// `-vv` adds verbosity and sets the log level to DEBUG.
    /// `-vvv` adds verbosity and sets the log level to TRACE.
    /// To change the log level without setting verbosity, use the `ROLLING_PLZ_LOG`
    /// (or `RELEASE_PLZ_LOG`) environment variable. E.g. `ROLLING_PLZ_LOG=DEBUG`.
    #[arg(
        short,
        long,
        global = true,
        action = clap::ArgAction::Count,
    )]
    verbose: u8,
}

impl CliArgs {
    pub fn verbosity(&self) -> anyhow::Result<Option<LevelFilter>> {
        let level = match self.verbose {
            0 => None,
            1 => Some(LevelFilter::INFO),
            2 => Some(LevelFilter::DEBUG),
            3 => Some(LevelFilter::TRACE),
            _ => bail!("invalid verbosity level. Use -v, -vv, or -vvv."),
        };
        Ok(level)
    }
}

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Update package versions, dependency requirements and changelogs locally.
    Update(Update),
    /// Open or update a pull request for the next release.
    ///
    /// The pull request contains version changes and changelog entries based on commit messages.
    ReleasePr(ReleasePr),
    /// Publish prepared versions to a Cargo registry and tag them in Git.
    ///
    /// You can run this command in CI on every commit to the main branch.
    Release(Release),
    /// Generate command autocompletions for various shells.
    GenerateCompletions(GenerateCompletions),
    /// Check if a newer version of rolling-plz is available.
    CheckUpdates,
    /// Write the JSON schema of the rolling-plz.toml / release-plz.toml configuration
    /// to .schema/latest.json
    GenerateSchema,
    /// Adopt a Cargo workspace for rolling versioning.
    ///
    /// Rewrites `version.workspace = true` to explicit per-crate versions, adds caret
    /// version requirements to internal normal and build path dependencies, and creates
    /// a minimal `rolling-plz.toml` if no config file exists.
    Adopt(Adopt),
    /// Initialize rolling-plz for the current GitHub repository.
    ///
    /// Stores the necessary tokens in the GitHub repository secrets and generates the
    /// rolling-plz.yml GitHub Actions workflow file.
    Init(Init),
    /// Edit the version of a package in Cargo.toml and changelog.
    ///
    /// Specify a version with the syntax `<package_name>@<version>`.
    /// E.g. `rolling-plz set-version my-crate@1.2.3`.
    ///
    /// Separate versions with a space to set multiple versions.
    /// E.g. `rolling-plz set-version my-crate1@0.1.2 my-crate2@0.2.0`.
    ///
    /// For single package projects, you can omit `<package_name>@`.
    /// E.g. `rolling-plz set-version 1.2.3`.
    ///
    /// In workspaces with `workspace.package.version`, omitting `<package_name>@` updates
    /// the workspace version and the changelogs of all packages inheriting it.
    ///
    /// Note that this command is meant to edit the versions of the packages of your workspace, not the
    /// version of your dependencies.
    SetVersion(SetVersion),
}

#[derive(ValueEnum, Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputType {
    Json,
}
