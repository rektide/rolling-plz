use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Context as _;
use cargo_metadata::{
    camino::{Utf8Path, Utf8PathBuf},
    semver::Version,
};
use cargo_utils::{DepKind, LocalManifest, canonical_local_manifest, workspace_manifest};
use toml_edit::TableLike;

use crate::{PackagePath as _, fs_utils::canonicalize_utf8};

/// A single field change planned for a `Cargo.toml` manifest during workspace adoption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFieldChange {
    pub field: String,
    pub previous: String,
    pub current: String,
}

/// Planned edits for a single `Cargo.toml` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestAdoption {
    pub path: Utf8PathBuf,
    pub changes: Vec<ManifestFieldChange>,
    updated_contents: String,
}

impl ManifestAdoption {
    /// Rendered `Cargo.toml` contents after applying the planned changes.
    #[must_use]
    pub fn updated_contents(&self) -> &str {
        &self.updated_contents
    }
}

/// Result of planning workspace adoption for rolling versioning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceAdoptPlan {
    pub workspace_root: Utf8PathBuf,
    pub manifests: Vec<ManifestAdoption>,
}

impl WorkspaceAdoptPlan {
    /// Whether any `Cargo.toml` manifest needs to be updated.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.manifests.is_empty()
    }

    /// Write all planned manifest changes to disk.
    pub fn apply(&self) -> anyhow::Result<()> {
        for manifest in &self.manifests {
            fs_err::write(&manifest.path, &manifest.updated_contents)
                .with_context(|| format!("failed to write {}", manifest.path))?;
        }
        Ok(())
    }
}

/// Plan the `Cargo.toml` edits needed to adopt a Cargo workspace for rolling versioning:
///
/// 1. Replace `version.workspace = true` in every workspace member with an explicit
///    `version = "<workspace_version>"`, and remove `[workspace.package] version`
///    once no workspace member inherits it.
/// 2. Add caret version requirements (`version = "<member_version>"`, never `=`)
///    to internal normal and build workspace path dependencies in `[workspace.dependencies]`
///    and member `[dependencies]` / `[build-dependencies]` (including `[target.*.dependencies]`
///    and `[target.*.build-dependencies]`) that lack a `version` field. Path-only
///    `[dev-dependencies]` (and `[workspace.dependencies]` entries only inherited as
///    `[dev-dependencies]`) are left untouched so Cargo can strip them on publish.
pub fn plan_adopt_workspace(manifest_path: &Utf8Path) -> anyhow::Result<WorkspaceAdoptPlan> {
    let metadata = cargo_utils::get_manifest_metadata(manifest_path)
        .with_context(|| format!("failed to read cargo metadata from {manifest_path}"))?;
    let ws_manifest_path = canonical_local_manifest(workspace_manifest(&metadata).as_ref())?;
    let workspace_root = ws_manifest_path
        .parent()
        .context("workspace manifest has no parent directory")?
        .to_path_buf();

    let workspace_packages = metadata.workspace_packages();

    let mut member_by_dir: HashMap<Utf8PathBuf, (String, Version)> = HashMap::new();
    let mut member_manifest_paths: Vec<(Utf8PathBuf, Version)> = Vec::new();
    for pkg in &workspace_packages {
        let pkg_dir = pkg.canonical_path()?;
        member_by_dir.insert(pkg_dir, (pkg.name.to_string(), pkg.version.clone()));
        let canonical_manifest = canonical_local_manifest(pkg.manifest_path.as_ref())?;
        member_manifest_paths.push((canonical_manifest, pkg.version.clone()));
    }

    // Load every unique manifest once so a root package manifest is never clobbered.
    let mut manifests: BTreeMap<Utf8PathBuf, LocalManifest> = BTreeMap::new();
    manifests.insert(
        ws_manifest_path.clone(),
        LocalManifest::try_new(&ws_manifest_path)?,
    );
    for (path, _) in &member_manifest_paths {
        if !manifests.contains_key(path) {
            manifests.insert(path.clone(), LocalManifest::try_new(path)?);
        }
    }

    let mut changes_by_file: BTreeMap<Utf8PathBuf, Vec<ManifestFieldChange>> = BTreeMap::new();
    let (ws_dep_used_in_non_dev, ws_dep_used_in_dev) =
        collect_workspace_dep_usage(&member_manifest_paths, &manifests);

    adopt_member_and_workspace_versions(
        &ws_manifest_path,
        &member_manifest_paths,
        &mut manifests,
        &mut changes_by_file,
    );
    adopt_workspace_dependencies(
        &ws_manifest_path,
        &workspace_root,
        &member_by_dir,
        &ws_dep_used_in_non_dev,
        &ws_dep_used_in_dev,
        &mut manifests,
        &mut changes_by_file,
    );
    adopt_member_dependencies(
        &member_manifest_paths,
        &member_by_dir,
        &mut manifests,
        &mut changes_by_file,
    )?;

    let adopted_manifests = changes_by_file
        .into_iter()
        .filter(|(_, changes)| !changes.is_empty())
        .map(|(path, changes)| {
            let updated_contents = manifests[&path].data.to_string();
            ManifestAdoption {
                path,
                changes,
                updated_contents,
            }
        })
        .collect();

    Ok(WorkspaceAdoptPlan {
        workspace_root,
        manifests: adopted_manifests,
    })
}

fn collect_workspace_dep_usage(
    member_manifest_paths: &[(Utf8PathBuf, Version)],
    manifests: &BTreeMap<Utf8PathBuf, LocalManifest>,
) -> (HashSet<String>, HashSet<String>) {
    let mut ws_dep_used_in_non_dev = HashSet::new();
    let mut ws_dep_used_in_dev = HashSet::new();
    for (path, _) in member_manifest_paths {
        let manifest = &manifests[path];
        for (kind, table) in manifest.get_package_dependency_tables() {
            for (dep_key, item) in table.iter() {
                if item
                    .as_table_like()
                    .and_then(|t| t.get("workspace"))
                    .and_then(toml_edit::Item::as_bool)
                    == Some(true)
                {
                    if kind == DepKind::Development {
                        ws_dep_used_in_dev.insert(dep_key.to_string());
                    } else {
                        ws_dep_used_in_non_dev.insert(dep_key.to_string());
                    }
                }
            }
        }
    }
    (ws_dep_used_in_non_dev, ws_dep_used_in_dev)
}

fn adopt_member_and_workspace_versions(
    ws_manifest_path: &Utf8PathBuf,
    member_manifest_paths: &[(Utf8PathBuf, Version)],
    manifests: &mut BTreeMap<Utf8PathBuf, LocalManifest>,
    changes_by_file: &mut BTreeMap<Utf8PathBuf, Vec<ManifestFieldChange>>,
) {
    for (path, version) in member_manifest_paths {
        let manifest = manifests.get_mut(path).expect("member manifest loaded");
        if manifest.version_is_inherited() {
            manifest.set_package_version(version);
            changes_by_file
                .entry(path.clone())
                .or_default()
                .push(ManifestFieldChange {
                    field: "package.version".to_string(),
                    previous: "workspace = true".to_string(),
                    current: format!("\"{version}\""),
                });
        }
    }

    let any_still_inherits = member_manifest_paths
        .iter()
        .any(|(path, _)| manifests[path].version_is_inherited());
    if !any_still_inherits {
        let root_manifest = manifests
            .get_mut(ws_manifest_path)
            .expect("workspace manifest loaded");
        if let Some(ws_version) = root_manifest.get_workspace_version() {
            remove_workspace_package_version(root_manifest);
            changes_by_file
                .entry(ws_manifest_path.clone())
                .or_default()
                .push(ManifestFieldChange {
                    field: "workspace.package.version".to_string(),
                    previous: format!("\"{ws_version}\""),
                    current: "(removed)".to_string(),
                });
        }
    }
}

fn adopt_workspace_dependencies(
    ws_manifest_path: &Utf8PathBuf,
    workspace_root: &Utf8Path,
    member_by_dir: &HashMap<Utf8PathBuf, (String, Version)>,
    ws_dep_used_in_non_dev: &HashSet<String>,
    ws_dep_used_in_dev: &HashSet<String>,
    manifests: &mut BTreeMap<Utf8PathBuf, LocalManifest>,
    changes_by_file: &mut BTreeMap<Utf8PathBuf, Vec<ManifestFieldChange>>,
) {
    let root_manifest = manifests
        .get_mut(ws_manifest_path)
        .expect("workspace manifest loaded");
    let Some(ws_deps) = root_manifest
        .data
        .get_mut("workspace")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|ws| ws.get_mut("dependencies"))
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };
    for (dep_key, item) in ws_deps.iter_mut() {
        let key_str = dep_key.get().to_string();
        if ws_dep_used_in_dev.contains(&key_str) && !ws_dep_used_in_non_dev.contains(&key_str) {
            continue;
        }
        if let Some(target_version) =
            match_versionless_internal_path_dep(&key_str, item, workspace_root, member_by_dir)
            && insert_caret_version(item, &target_version)
        {
            changes_by_file
                .entry(ws_manifest_path.clone())
                .or_default()
                .push(ManifestFieldChange {
                    field: format!("workspace.dependencies.{key_str}.version"),
                    previous: "(unset)".to_string(),
                    current: format!("\"{target_version}\""),
                });
        }
    }
}

fn adopt_member_dependencies(
    member_manifest_paths: &[(Utf8PathBuf, Version)],
    member_by_dir: &HashMap<Utf8PathBuf, (String, Version)>,
    manifests: &mut BTreeMap<Utf8PathBuf, LocalManifest>,
    changes_by_file: &mut BTreeMap<Utf8PathBuf, Vec<ManifestFieldChange>>,
) -> anyhow::Result<()> {
    for (path, _) in member_manifest_paths {
        let manifest_dir = path
            .parent()
            .context("member manifest has no parent directory")?
            .to_path_buf();
        let manifest = manifests.get_mut(path).expect("member manifest loaded");
        let file_changes = changes_by_file.entry(path.clone()).or_default();
        for (table_label, table) in collect_non_dev_dep_tables_mut(manifest) {
            for (dep_key, item) in table.iter_mut() {
                let key_str = dep_key.get().to_string();
                if let Some(target_version) = match_versionless_internal_path_dep(
                    &key_str,
                    item,
                    &manifest_dir,
                    member_by_dir,
                ) && insert_caret_version(item, &target_version)
                {
                    file_changes.push(ManifestFieldChange {
                        field: format!("{table_label}.{key_str}.version"),
                        previous: "(unset)".to_string(),
                        current: format!("\"{target_version}\""),
                    });
                }
            }
        }
    }
    Ok(())
}

fn remove_workspace_package_version(manifest: &mut LocalManifest) {
    let Some(ws_table) = manifest
        .data
        .get_mut("workspace")
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };
    let remove_package_table = ws_table
        .get_mut("package")
        .and_then(toml_edit::Item::as_table_like_mut)
        .is_some_and(|pkg_table| {
            pkg_table.remove("version");
            pkg_table.is_empty()
        });
    if remove_package_table {
        ws_table.remove("package");
    }
}

/// Collect mutable references to normal and build dependency tables (top-level and target-specific),
/// intentionally excluding `[dev-dependencies]` and `[target.*.dev-dependencies]`.
fn collect_non_dev_dep_tables_mut(
    manifest: &mut LocalManifest,
) -> Vec<(String, &mut dyn TableLike)> {
    let root = manifest.data.as_table_mut();
    let mut tables: Vec<(String, &mut dyn TableLike)> = Vec::new();
    for (k, v) in root.iter_mut() {
        let key_str = k.get().to_string();
        if matches!(key_str.as_str(), "dependencies" | "build-dependencies") {
            if let Some(table) = v.as_table_like_mut() {
                tables.push((key_str, table));
            }
        } else if key_str == "target"
            && let Some(targets) = v.as_table_like_mut()
        {
            for (cfg_key, cfg_val) in targets.iter_mut() {
                let cfg_str = cfg_key.get().to_string();
                if let Some(cfg_table) = cfg_val.as_table_like_mut() {
                    for (dep_table_key, dep_table_val) in cfg_table.iter_mut() {
                        let dep_table_name = dep_table_key.get().to_string();
                        if matches!(
                            dep_table_name.as_str(),
                            "dependencies" | "build-dependencies"
                        ) && let Some(table) = dep_table_val.as_table_like_mut()
                        {
                            tables.push((format!("target.{cfg_str}.{dep_table_name}"), table));
                        }
                    }
                }
            }
        }
    }
    tables
}

/// If `item` is a workspace-internal path dependency lacking a `version` requirement,
/// return the target workspace member's version.
fn match_versionless_internal_path_dep(
    dep_key: &str,
    item: &toml_edit::Item,
    manifest_dir: &Utf8Path,
    member_by_dir: &HashMap<Utf8PathBuf, (String, Version)>,
) -> Option<Version> {
    let table = item.as_table_like()?;
    if table.contains_key("version") {
        return None;
    }
    if table.get("workspace").and_then(toml_edit::Item::as_bool) == Some(true) {
        return None;
    }
    let rel_path = table.get("path")?.as_str()?;
    let dep_dir = canonicalize_utf8(&manifest_dir.join(rel_path)).ok()?;
    let (target_name, target_version) = member_by_dir.get(&dep_dir)?;
    let expected_name = table
        .get("package")
        .and_then(toml_edit::Item::as_str)
        .unwrap_or(dep_key);
    (expected_name == target_name).then(|| target_version.clone())
}

/// Insert a caret version requirement (e.g. `"0.1.0"`, never `"=0.1.0"`) into a dependency item.
fn insert_caret_version(item: &mut toml_edit::Item, version: &Version) -> bool {
    let req = version.to_string();
    if let Some(inline) = item.as_inline_table_mut() {
        inline.insert("version", toml_edit::Value::from(req));
        inline.fmt();
        true
    } else if let Some(table) = item.as_table_mut() {
        table.insert("version", toml_edit::value(req));
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_utils::Utf8TempDir;

    #[test]
    fn adopt_rewrites_workspace_version_and_adds_caret_internal_deps_skipping_dev_deps() {
        let dir = Utf8TempDir::new().unwrap();
        let root = dir.path();

        fs_err::create_dir_all(root.join("crates/core/src")).unwrap();
        fs_err::create_dir_all(root.join("crates/cli/src")).unwrap();
        fs_err::create_dir_all(root.join("crates/test_helper/src")).unwrap();

        fs_err::write(
            root.join("Cargo.toml"),
            r#"[workspace]
members = ["crates/*"]
resolver = "3"

[workspace.package]
version = "0.4.2"
edition = "2024"

[workspace.dependencies]
core-lib = { package = "my-core", path = "crates/core" }
test_helper = { path = "crates/test_helper" }
"#,
        )
        .unwrap();

        fs_err::write(
            root.join("crates/core/Cargo.toml"),
            r#"[package]
name = "my-core"
version.workspace = true
edition.workspace = true

[dev-dependencies]
test_helper.workspace = true
"#,
        )
        .unwrap();
        fs_err::write(root.join("crates/core/src/lib.rs"), "").unwrap();

        fs_err::write(
            root.join("crates/cli/Cargo.toml"),
            r#"[package]
name = "my-cli"
version = { workspace = true }
edition.workspace = true

[dependencies]
core-lib.workspace = true

[build-dependencies]
my-core = { path = "../core" }

[dev-dependencies]
test_helper = { path = "../test_helper" }
"#,
        )
        .unwrap();
        fs_err::write(root.join("crates/cli/src/lib.rs"), "").unwrap();

        fs_err::write(
            root.join("crates/test_helper/Cargo.toml"),
            r#"[package]
name = "test_helper"
version.workspace = true
edition.workspace = true
publish = false
"#,
        )
        .unwrap();
        fs_err::write(root.join("crates/test_helper/src/lib.rs"), "").unwrap();

        let plan = plan_adopt_workspace(&root.join("Cargo.toml")).unwrap();
        assert!(plan.has_changes());

        // Dry run didn't touch files yet.
        assert!(
            fs_err::read_to_string(root.join("crates/core/Cargo.toml"))
                .unwrap()
                .contains("version.workspace = true")
        );

        plan.apply().unwrap();

        let root_toml = fs_err::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(
            !root_toml.contains("version = \"0.4.2\"\nedition"),
            "{root_toml}"
        );
        assert!(root_toml.contains("edition = \"2024\""), "{root_toml}");
        assert!(
            root_toml.contains(
                r#"core-lib = { package = "my-core", path = "crates/core", version = "0.4.2" }"#
            ),
            "{root_toml}"
        );
        // `test_helper` in `[workspace.dependencies]` is only inherited by `[dev-dependencies]`,
        // so it must stay path-only!
        assert!(
            root_toml.contains(r#"test_helper = { path = "crates/test_helper" }"#),
            "{root_toml}"
        );

        let core_toml = fs_err::read_to_string(root.join("crates/core/Cargo.toml")).unwrap();
        assert!(core_toml.contains("version = \"0.4.2\""), "{core_toml}");
        assert!(!core_toml.contains("version.workspace"), "{core_toml}");

        let cli_toml = fs_err::read_to_string(root.join("crates/cli/Cargo.toml")).unwrap();
        assert!(cli_toml.contains("version = \"0.4.2\""), "{cli_toml}");
        assert!(
            cli_toml.contains(r#"my-core = { path = "../core", version = "0.4.2" }"#),
            "{cli_toml}"
        );
        assert!(
            cli_toml.contains(r#"test_helper = { path = "../test_helper" }"#),
            "{cli_toml}"
        );
        assert!(!cli_toml.contains("=0.4.2"), "{cli_toml}");

        // Second run is a no-op (idempotent).
        let second = plan_adopt_workspace(&root.join("Cargo.toml")).unwrap();
        assert!(!second.has_changes(), "{second:?}");
    }
}
