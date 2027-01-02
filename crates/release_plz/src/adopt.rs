use anyhow::Context as _;
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use rolling_plz_core::adopt::{WorkspaceAdoptPlan, plan_adopt_workspace};

use crate::{
    args::config_path::{DEFAULT_CONFIG_PATHS, default_versioning_for_path},
    config::Versioning,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct AdoptOptions {
    pub dry_run: bool,
    pub git_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigAdoption {
    Create {
        path: Utf8PathBuf,
        contents: String,
        git_only: bool,
    },
    Existing {
        path: Utf8PathBuf,
        defaults_to_independent: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptPlan {
    pub workspace: WorkspaceAdoptPlan,
    pub config: ConfigAdoption,
}

impl AdoptPlan {
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.workspace.has_changes() || matches!(self.config, ConfigAdoption::Create { .. })
    }

    pub fn apply(&self) -> anyhow::Result<()> {
        self.workspace.apply()?;
        if let ConfigAdoption::Create { path, contents, .. } = &self.config {
            fs_err::write(path, contents).with_context(|| format!("failed to write {path}"))?;
        }
        Ok(())
    }

    /// Format a change-receipt summary listing every modified/created file (`previous -> current`)
    /// or `unchanged`.
    #[must_use]
    pub fn format_receipt(&self, dry_run: bool) -> String {
        let mut lines = Vec::new();
        if dry_run {
            lines.push("Dry run — no files were written.".to_string());
        }
        if !self.has_changes() {
            if let ConfigAdoption::Existing {
                path,
                defaults_to_independent,
            } = &self.config
            {
                let rel = display_rel(&self.workspace.workspace_root, path);
                let note = existing_config_note(*defaults_to_independent);
                lines.push(format!("{rel}: unchanged (existing config){note}"));
            }
            lines.push("Workspace is already adopted for rolling-plz (unchanged).".to_string());
            return lines.join("\n");
        }

        for manifest in &self.workspace.manifests {
            let rel = display_rel(&self.workspace.workspace_root, &manifest.path);
            lines.push(format!("{rel}:"));
            for change in &manifest.changes {
                lines.push(format!(
                    "  - {}: {} -> {}",
                    change.field, change.previous, change.current
                ));
            }
        }

        match &self.config {
            ConfigAdoption::Create { path, git_only, .. } => {
                let rel = display_rel(&self.workspace.workspace_root, path);
                let mode = if *git_only {
                    "created ([workspace], git_only = true)"
                } else {
                    "created ([workspace])"
                };
                lines.push(format!("{rel}: (absent) -> {mode}"));
            }
            ConfigAdoption::Existing {
                path,
                defaults_to_independent,
            } => {
                let rel = display_rel(&self.workspace.workspace_root, path);
                let note = existing_config_note(*defaults_to_independent);
                lines.push(format!("{rel}: unchanged (existing config){note}"));
            }
        }

        lines.join("\n")
    }
}

fn existing_config_note(defaults_to_independent: bool) -> &'static str {
    if defaults_to_independent {
        " (note: defaults to `versioning = \"independent\"` unless `versioning = \"rolling\"` is set or renamed to `rolling-plz.toml`)"
    } else {
        ""
    }
}

pub fn plan_adoption(manifest_path: &Utf8Path, options: AdoptOptions) -> anyhow::Result<AdoptPlan> {
    let workspace = plan_adopt_workspace(manifest_path)?;
    let config = plan_config_adoption(&workspace.workspace_root, options.git_only);
    Ok(AdoptPlan { workspace, config })
}

pub fn adopt(manifest_path: &Utf8Path, options: AdoptOptions) -> anyhow::Result<AdoptPlan> {
    let plan = plan_adoption(manifest_path, options)?;
    if !options.dry_run {
        plan.apply()?;
    }
    Ok(plan)
}

fn plan_config_adoption(workspace_root: &Utf8Path, git_only: bool) -> ConfigAdoption {
    for candidate in DEFAULT_CONFIG_PATHS {
        let path = workspace_root.join(candidate);
        if path.is_file() {
            let defaults_to_independent =
                default_versioning_for_path(path.as_std_path()) == Versioning::Independent;
            return ConfigAdoption::Existing {
                path,
                defaults_to_independent,
            };
        }
    }

    let path = workspace_root.join("rolling-plz.toml");
    let contents = if git_only {
        "[workspace]\ngit_only = true\n".to_string()
    } else {
        "[workspace]\n# Rolling versioning is enabled by default in rolling-plz.toml.\n".to_string()
    };
    ConfigAdoption::Create {
        path,
        contents,
        git_only,
    }
}

fn display_rel(root: &Utf8Path, path: &Utf8Path) -> String {
    path.strip_prefix(root)
        .map_or_else(|_| path.to_string(), ToString::to_string)
}
