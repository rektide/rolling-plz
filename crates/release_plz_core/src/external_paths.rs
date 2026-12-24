//! Preserve out-of-repository relative path references in temporary checkouts.
//!
//! Temporary repository copies (`TempRepo`) and reconstructed Git worktrees
//! (`ReconstructedWorkspace`) place a checkout inside a throwaway temporary
//! directory. When a workspace (or any transitive external workspace it
//! path-depends on) declares relative paths that escape the repository root
//! (`../sibling`, `../../other/dep`, etc.), Cargo fails to load manifests unless
//! matching links exist beside the temporary checkout.
//!
//! Rather than rewriting `Cargo.toml` inside the checkout (which would cause
//! false diffs in package equality checks), this module discovers the minimal
//! set of external relative path anchors referenced from the checkout and
//! symlinks them into the temporary parent hierarchy. Dropping the temporary
//! directory removes only the symlinks, never the real targets.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io;

use anyhow::Context as _;
use cargo_metadata::camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use tracing::{debug, warn};

use crate::fs_utils;

/// Files/directories directly inside an ancestor directory that are linked when
/// the ancestor directory itself is referenced as a Cargo package or workspace
/// (e.g. `path = ".."`). Other sibling members/dependencies are linked by name
/// as the manifest walk discovers them.
const ANCESTOR_PACKAGE_ENTRIES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    ".cargo",
    "src",
    "build.rs",
    "benches",
    "examples",
    "tests",
    "README.md",
    "LICENSE",
    "LICENSE-APACHE",
    "LICENSE-MIT",
];

/// A lexically normalized relative path anchored at a repository root.
///
/// Represents walking `up` parent directories above the repository root, then
/// descending through `tail`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct RelFromRoot {
    up: usize,
    tail: Vec<String>,
}

impl RelFromRoot {
    fn root() -> Self {
        Self {
            up: 0,
            tail: Vec::new(),
        }
    }

    fn from_repo_relative(rel: &Utf8Path) -> Option<Self> {
        Self::root().join_relative(rel)
    }

    fn join_relative(&self, rel: &Utf8Path) -> Option<Self> {
        let mut up = self.up;
        let mut tail = self.tail.clone();
        for component in rel.components() {
            match component {
                Utf8Component::CurDir => {}
                Utf8Component::Normal(segment) => tail.push(segment.to_owned()),
                Utf8Component::ParentDir => {
                    if tail.pop().is_none() {
                        up += 1;
                    }
                }
                Utf8Component::RootDir | Utf8Component::Prefix(_) => return None,
            }
        }
        Some(Self { up, tail })
    }

    /// Step one level up toward the filesystem root, returning the parent and
    /// the path segment that was stepped out of (needed to compute the child's
    /// relative path inside an enclosing workspace).
    fn step_parent(&self, original_root: &Utf8Path) -> Option<(Self, String)> {
        if let Some((last, rest)) = self.tail.split_last() {
            return Some((
                Self {
                    up: self.up,
                    tail: rest.to_vec(),
                },
                last.clone(),
            ));
        }
        let current_disk = ancestor_path(original_root, self.up)?;
        let segment = current_disk.file_name()?.to_owned();
        // Ensure the parent actually exists on disk (don't climb past `/`).
        current_disk.parent()?;
        Some((
            Self {
                up: self.up + 1,
                tail: Vec::new(),
            },
            segment,
        ))
    }

    /// Resolve this coordinate to a real directory/file on disk:
    /// - `up == 0` resolves inside `checkout_root` (reflecting the checked-out commit).
    /// - `up > 0` resolves relative to `original_root` on the host filesystem.
    fn resolve_on_disk(
        &self,
        checkout_root: &Utf8Path,
        original_root: &Utf8Path,
    ) -> Option<Utf8PathBuf> {
        let base = if self.up == 0 {
            checkout_root
        } else {
            ancestor_path(original_root, self.up)?
        };
        let mut path = base.to_path_buf();
        for segment in &self.tail {
            path.push(segment);
        }
        Some(path)
    }

    /// Simplify coordinates that climb above `original_root` and re-enter an
    /// ancestor leading back toward `original_root` (e.g., `../../src/winstate`
    /// from `/home/user/src/tta` simplifies to `../winstate`).
    fn simplify_against_ancestors(&self, original_root: &Utf8Path) -> Option<Self> {
        // Verify `original_root` actually has `self.up` parents.
        ancestor_path(original_root, self.up)?;
        let mut up = self.up;
        let mut tail = self.tail.clone();
        while up > 0 && !tail.is_empty() {
            let child_toward_root = ancestor_path(original_root, up - 1)?;
            if child_toward_root.file_name() == Some(tail[0].as_str()) {
                up -= 1;
                tail.remove(0);
            } else {
                break;
            }
        }
        Some(Self { up, tail })
    }
}

/// Discovered external relative path links needed for a temporary checkout.
#[derive(Debug, Default, Clone)]
pub(crate) struct ExternalPathPlan {
    /// Maximum parent-directory levels (`..`) escaped above the repository root
    /// across all discovered direct and transitive relative paths.
    max_up: usize,
    /// Required symlinks keyed by `(up_level, entry_name)` -> canonical real target.
    links: BTreeMap<(usize, String), Utf8PathBuf>,
}

impl ExternalPathPlan {
    /// Discover all out-of-repo relative path anchors referenced directly or
    /// transitively from `checkout_root`, resolving external targets relative
    /// to `original_root`.
    pub(crate) fn discover(
        checkout_root: &Utf8Path,
        original_root: &Utf8Path,
        manifest_rel_dir: Option<&Utf8Path>,
    ) -> Self {
        let orig_root = fs_utils::canonicalize_utf8(original_root)
            .unwrap_or_else(|_| original_root.to_path_buf());
        let mut discovery = Discovery::new(checkout_root, &orig_root);
        discovery.enqueue(RelFromRoot::root());
        if let Some(rel) = manifest_rel_dir
            && !rel.as_str().is_empty()
            && let Some(coord) = RelFromRoot::from_repo_relative(rel)
        {
            discovery.enqueue(coord);
        }
        discovery.run();
        discovery.plan
    }

    /// Number of nested directory levels inside a temporary directory needed so
    /// every discovered `..` traversal stays inside the temporary directory.
    #[must_use]
    pub(crate) fn required_depth(&self, original_root: &Utf8Path) -> usize {
        let orig_root = fs_utils::canonicalize_utf8(original_root)
            .unwrap_or_else(|_| original_root.to_path_buf());
        let max_supported = max_supported_depth(&orig_root);
        self.max_up.max(1).min(max_supported)
    }

    /// Create all planned symlinks inside `temp_base` relative to `checkout_root`.
    ///
    /// Never creates links outside `temp_base` and skips entries that already exist.
    pub(crate) fn materialize(&self, checkout_root: &Utf8Path, temp_base: &Utf8Path) {
        if self.links.is_empty() {
            return;
        }
        let Some(available_depth) = relative_depth_within(checkout_root, temp_base) else {
            debug!(
                "checkout {checkout_root:?} is not nested inside temp_base {temp_base:?}; skipping external links"
            );
            return;
        };
        let canonical_base =
            fs_utils::canonicalize_utf8(temp_base).unwrap_or_else(|_| temp_base.to_path_buf());

        for ((up, entry_name), real_target) in &self.links {
            if *up == 0 || *up > available_depth {
                debug!(
                    "skipping external link {entry_name:?} at depth {up} (available depth {available_depth})"
                );
                continue;
            }
            let Some(link_parent) = ancestor_path(checkout_root, *up) else {
                continue;
            };
            let canonical_parent = fs_utils::canonicalize_utf8(link_parent)
                .unwrap_or_else(|_| link_parent.to_path_buf());
            if !canonical_parent.starts_with(&canonical_base) {
                debug!(
                    "refusing to create external link outside temp dir: parent={canonical_parent:?}, base={canonical_base:?}"
                );
                continue;
            }
            let link_path = link_parent.join(entry_name);
            if fs_err::symlink_metadata(&link_path).is_ok() {
                continue;
            }
            match create_external_symlink(real_target, &link_path) {
                Ok(()) => {
                    debug!("linked external path {link_path:?} -> {real_target:?}");
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => {
                    warn!(
                        "cannot create symlink {link_path:?} -> {real_target:?} for external path dependency: {err}"
                    );
                }
            }
        }
    }
}

/// Create the intermediate ancestor directories inside `temp_base` needed for a
/// checkout at `depth` (matching `original_root`'s parent directory names) and
/// return the parent directory where the checkout root directory should be placed.
///
/// For `depth <= 1`, no extra directories are created and `temp_base` is returned.
pub(crate) fn prepare_checkout_parent(
    temp_base: &Utf8Path,
    original_root: &Utf8Path,
    depth: usize,
) -> anyhow::Result<Utf8PathBuf> {
    if depth <= 1 {
        return Ok(temp_base.to_path_buf());
    }
    let orig_root =
        fs_utils::canonicalize_utf8(original_root).unwrap_or_else(|_| original_root.to_path_buf());
    let mut intermediate_names = Vec::new();
    for level in 1..depth {
        let Some(anc) = ancestor_path(&orig_root, level) else {
            break;
        };
        let Some(name) = anc.file_name() else {
            break;
        };
        intermediate_names.push(name.to_owned());
    }
    intermediate_names.reverse();

    let mut parent = temp_base.to_path_buf();
    for name in intermediate_names {
        parent.push(name);
    }
    if parent != temp_base {
        fs_err::create_dir_all(&parent).with_context(|| {
            format!("cannot create nested temporary parent directory {parent:?}")
        })?;
    }
    Ok(parent)
}

/// Discover and materialize any external path links needed for an already
/// existing temporary checkout (for example, after checking out a historical
/// commit in `TempRepo`).
pub(crate) fn ensure_links_in_checkout(
    checkout_root: &Utf8Path,
    temp_base: &Utf8Path,
    original_root: &Utf8Path,
    manifest_rel_dir: Option<&Utf8Path>,
) {
    let plan = ExternalPathPlan::discover(checkout_root, original_root, manifest_rel_dir);
    plan.materialize(checkout_root, temp_base);
}

/// Compute the relative directory of `manifest_dir` inside `repo_root`, if any.
pub(crate) fn manifest_relative_dir(
    repo_root: &Utf8Path,
    manifest_dir: &Utf8Path,
) -> Option<Utf8PathBuf> {
    if let Ok(rel) = manifest_dir.strip_prefix(repo_root) {
        return (!rel.as_str().is_empty()).then(|| rel.to_path_buf());
    }
    let canon_repo = fs_utils::canonicalize_utf8(repo_root).ok()?;
    let canon_manifest = fs_utils::canonicalize_utf8(manifest_dir).ok()?;
    let rel = canon_manifest.strip_prefix(&canon_repo).ok()?;
    (!rel.as_str().is_empty()).then(|| rel.to_path_buf())
}

struct Discovery<'a> {
    checkout_root: &'a Utf8Path,
    original_root: &'a Utf8Path,
    queue: VecDeque<RelFromRoot>,
    visited_dirs: HashSet<RelFromRoot>,
    plan: ExternalPathPlan,
}

impl<'a> Discovery<'a> {
    fn new(checkout_root: &'a Utf8Path, original_root: &'a Utf8Path) -> Self {
        Self {
            checkout_root,
            original_root,
            queue: VecDeque::new(),
            visited_dirs: HashSet::new(),
            plan: ExternalPathPlan::default(),
        }
    }

    fn enqueue(&mut self, coord: RelFromRoot) {
        if !self.visited_dirs.contains(&coord) {
            self.queue.push_back(coord);
        }
    }

    fn run(&mut self) {
        while let Some(dir) = self.queue.pop_front() {
            if !self.visited_dirs.insert(dir.clone()) {
                continue;
            }
            let Some(disk_dir) = dir.resolve_on_disk(self.checkout_root, self.original_root) else {
                continue;
            };
            self.inspect_cargo_config(&dir, &disk_dir);
            self.inspect_manifest(&dir, &disk_dir);
        }
    }

    fn inspect_cargo_config(&mut self, dir: &RelFromRoot, disk_dir: &Utf8Path) {
        for rel_config in [".cargo/config.toml", ".cargo/config"] {
            let config_path = disk_dir.join(rel_config);
            if !config_path.is_file() {
                continue;
            }
            let Ok(contents) = fs_err::read_to_string(&config_path) else {
                continue;
            };
            let Ok(table) = contents.parse::<toml::Table>() else {
                debug!("skipping unparseable Cargo config {config_path:?}");
                continue;
            };
            if let Some(patch) = table.get("patch").and_then(toml::Value::as_table) {
                for source_table in patch.values().filter_map(toml::Value::as_table) {
                    for dep_path in extract_table_dep_paths(source_table) {
                        self.record_and_enqueue(dir, dep_path);
                    }
                }
            }
            if let Some(source) = table.get("source").and_then(toml::Value::as_table) {
                for source_table in source.values().filter_map(toml::Value::as_table) {
                    for key in ["directory", "local-registry"] {
                        if let Some(path) = source_table.get(key).and_then(toml::Value::as_str) {
                            self.record_external_path(dir, path);
                        }
                    }
                }
            }
        }
    }

    fn inspect_manifest(&mut self, dir: &RelFromRoot, disk_dir: &Utf8Path) {
        let manifest_path = disk_dir.join("Cargo.toml");
        if !manifest_path.is_file() {
            return;
        }
        let Ok(contents) = fs_err::read_to_string(&manifest_path) else {
            return;
        };
        let Ok(table) = contents.parse::<toml::Table>() else {
            debug!("skipping unparseable manifest {manifest_path:?}");
            return;
        };

        // 1. Workspace members (or enclosing workspace discovery when not a workspace root).
        if let Some(workspace) = table.get("workspace").and_then(toml::Value::as_table) {
            let members = string_array(workspace.get("members"));
            let excludes = string_array(workspace.get("exclude"));
            for member_rel in expand_workspace_members(disk_dir, &members, &excludes) {
                self.record_and_enqueue(dir, &member_rel);
            }
            if let Some(ws_deps) = workspace
                .get("dependencies")
                .and_then(toml::Value::as_table)
            {
                for dep_path in extract_table_dep_paths(ws_deps) {
                    self.record_and_enqueue(dir, dep_path);
                }
            }
        } else if let Some(explicit_ws) = table
            .get("package")
            .and_then(toml::Value::as_table)
            .and_then(|pkg| pkg.get("workspace"))
            .and_then(toml::Value::as_str)
        {
            self.record_and_enqueue(dir, explicit_ws);
        } else {
            self.discover_enclosing_workspace(dir);
        }

        // 2. Direct, target-specific, patched, and replaced path dependencies.
        for dep_path in extract_manifest_dep_paths(&table) {
            self.record_and_enqueue(dir, dep_path);
        }

        // 3. Non-package relative file paths (README, license-file, build script, targets).
        for file_path in extract_manifest_file_paths(&table) {
            self.record_external_path(dir, file_path);
        }
    }

    /// Walk upward from `dir` looking for the nearest ancestor `Cargo.toml`
    /// with `[workspace]` that owns `dir`, matching Cargo's workspace discovery.
    fn discover_enclosing_workspace(&mut self, dir: &RelFromRoot) {
        let mut current = dir.clone();
        let mut rel_segments = Vec::new();
        while let Some((parent, segment)) = current.step_parent(self.original_root) {
            rel_segments.push(segment);
            let Some(parent_disk) = parent.resolve_on_disk(self.checkout_root, self.original_root)
            else {
                break;
            };
            let manifest_path = parent_disk.join("Cargo.toml");
            if manifest_path.is_file()
                && let Ok(contents) = fs_err::read_to_string(&manifest_path)
                && let Ok(table) = contents.parse::<toml::Table>()
                && let Some(workspace) = table.get("workspace").and_then(toml::Value::as_table)
            {
                let rel_path: String = rel_segments
                    .iter()
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("/");
                if workspace_contains_member(&table, workspace, &rel_path) {
                    self.record_coord(&parent);
                    self.enqueue(parent);
                }
                // Cargo stops at the first ancestor manifest containing `[workspace]`.
                break;
            }
            current = parent;
        }
    }

    fn record_and_enqueue(&mut self, base: &RelFromRoot, rel_str: &str) {
        if let Some(simplified) = self.record_external_path(base, rel_str) {
            self.enqueue(simplified);
        }
    }

    fn record_external_path(&mut self, base: &RelFromRoot, rel_str: &str) -> Option<RelFromRoot> {
        let raw = base.join_relative(Utf8Path::new(rel_str))?;
        let simplified = raw.simplify_against_ancestors(self.original_root)?;
        if raw.up > 0 {
            // Only record links and depth for targets that actually exist on disk.
            let target_disk = simplified.resolve_on_disk(self.checkout_root, self.original_root)?;
            if fs_err::symlink_metadata(&target_disk).is_err() {
                return None;
            }
            self.plan.max_up = self.plan.max_up.max(raw.up);
            self.record_links_for_simplified(&simplified);
        }
        Some(simplified)
    }

    fn record_coord(&mut self, raw: &RelFromRoot) {
        let Some(simplified) = raw.simplify_against_ancestors(self.original_root) else {
            return;
        };
        if raw.up > 0 {
            let Some(target_disk) =
                simplified.resolve_on_disk(self.checkout_root, self.original_root)
            else {
                return;
            };
            if fs_err::symlink_metadata(&target_disk).is_err() {
                return;
            }
            self.plan.max_up = self.plan.max_up.max(raw.up);
            self.record_links_for_simplified(&simplified);
        }
    }

    fn record_links_for_simplified(&mut self, simplified: &RelFromRoot) {
        if simplified.up == 0 {
            return;
        }
        let Some(anc_dir) = ancestor_path(self.original_root, simplified.up) else {
            return;
        };
        if let Some(entry_name) = simplified.tail.first() {
            let real_entry = anc_dir.join(entry_name);
            if let Ok(canonical_target) = fs_utils::canonicalize_utf8(&real_entry) {
                self.plan
                    .links
                    .entry((simplified.up, entry_name.clone()))
                    .or_insert(canonical_target);
            }
        } else {
            // The ancestor directory itself is a Cargo package/workspace (e.g. `path = ".."`).
            // Link its Cargo-relevant entries without colliding with the path toward the repo.
            let blocked_name =
                ancestor_path(self.original_root, simplified.up - 1).and_then(Utf8Path::file_name);
            for entry_name in ANCESTOR_PACKAGE_ENTRIES {
                if blocked_name == Some(*entry_name) {
                    continue;
                }
                let real_entry = anc_dir.join(entry_name);
                if let Ok(canonical_target) = fs_utils::canonicalize_utf8(&real_entry) {
                    self.plan
                        .links
                        .entry((simplified.up, (*entry_name).to_owned()))
                        .or_insert(canonical_target);
                }
            }
        }
    }
}

fn ancestor_path(path: &Utf8Path, up: usize) -> Option<&Utf8Path> {
    let mut current = path;
    for _ in 0..up {
        current = current.parent()?;
    }
    Some(current)
}

fn max_supported_depth(original_root: &Utf8Path) -> usize {
    let mut depth = 1;
    let mut current = original_root;
    while let Some(parent) = current.parent() {
        if parent.file_name().is_some() && parent.parent().is_some() {
            depth += 1;
            current = parent;
        } else {
            break;
        }
    }
    depth
}

fn relative_depth_within(checkout_root: &Utf8Path, temp_base: &Utf8Path) -> Option<usize> {
    if let Ok(rel) = checkout_root.strip_prefix(temp_base) {
        let count = rel
            .components()
            .filter(|c| matches!(c, Utf8Component::Normal(_)))
            .count();
        return (count > 0).then_some(count);
    }
    let canon_checkout = fs_utils::canonicalize_utf8(checkout_root).ok()?;
    let canon_base = fs_utils::canonicalize_utf8(temp_base).ok()?;
    let rel = canon_checkout.strip_prefix(&canon_base).ok()?;
    let count = rel
        .components()
        .filter(|c| matches!(c, Utf8Component::Normal(_)))
        .count();
    (count > 0).then_some(count)
}

fn create_external_symlink(target: &Utf8Path, link: &Utf8Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target.as_std_path(), link.as_std_path())
    }
    #[cfg(windows)]
    {
        if fs_err::metadata(target)?.is_dir() {
            std::os::windows::fs::symlink_dir(target.as_std_path(), link.as_std_path())
        } else {
            std::os::windows::fs::symlink_file(target.as_std_path(), link.as_std_path())
        }
    }
}

fn string_array(value: Option<&toml::Value>) -> Vec<String> {
    value.and_then(toml::Value::as_array).map_or_default(|arr| {
        arr.iter()
            .filter_map(toml::Value::as_str)
            .map(ToOwned::to_owned)
            .collect()
    })
}

fn extract_table_dep_paths(table: &toml::Table) -> Vec<&str> {
    table
        .values()
        .filter_map(toml::Value::as_table)
        .filter_map(|dep| dep.get("path").and_then(toml::Value::as_str))
        .collect()
}

fn extract_manifest_dep_paths(table: &toml::Table) -> Vec<&str> {
    let mut paths = Vec::new();
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = table.get(section).and_then(toml::Value::as_table) {
            paths.extend(extract_table_dep_paths(deps));
        }
    }
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        for target_table in targets.values().filter_map(toml::Value::as_table) {
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(deps) = target_table.get(section).and_then(toml::Value::as_table) {
                    paths.extend(extract_table_dep_paths(deps));
                }
            }
        }
    }
    if let Some(patch) = table.get("patch").and_then(toml::Value::as_table) {
        for source_table in patch.values().filter_map(toml::Value::as_table) {
            paths.extend(extract_table_dep_paths(source_table));
        }
    }
    if let Some(replace) = table.get("replace").and_then(toml::Value::as_table) {
        paths.extend(extract_table_dep_paths(replace));
    }
    paths
}

fn extract_manifest_file_paths(table: &toml::Table) -> Vec<&str> {
    let mut paths = Vec::new();
    if let Some(package) = table.get("package").and_then(toml::Value::as_table) {
        for key in ["readme", "license-file", "build"] {
            if let Some(path) = package.get(key).and_then(toml::Value::as_str) {
                paths.push(path);
            }
        }
    }
    if let Some(lib) = table.get("lib").and_then(toml::Value::as_table)
        && let Some(path) = lib.get("path").and_then(toml::Value::as_str)
    {
        paths.push(path);
    }
    for array_section in ["bin", "example", "test", "bench"] {
        if let Some(targets) = table.get(array_section).and_then(toml::Value::as_array) {
            for target in targets.iter().filter_map(toml::Value::as_table) {
                if let Some(path) = target.get("path").and_then(toml::Value::as_str) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

fn workspace_contains_member(
    manifest_table: &toml::Table,
    workspace: &toml::Table,
    rel_path: &str,
) -> bool {
    let rel_norm = normalize_pattern(rel_path);
    let excludes: Vec<String> = string_array(workspace.get("exclude"))
        .into_iter()
        .map(|p| normalize_pattern(&p))
        .collect();
    if is_excluded(&rel_norm, &excludes) {
        return false;
    }
    let members: Vec<String> = string_array(workspace.get("members"))
        .into_iter()
        .map(|p| normalize_pattern(&p))
        .collect();
    if !members.is_empty() {
        return members
            .iter()
            .any(|pattern| glob_match_path(pattern, &rel_norm));
    }
    // A workspace without explicit `members` owns packages referenced as path
    // dependencies of its root package.
    extract_manifest_dep_paths(manifest_table)
        .into_iter()
        .any(|dep| normalize_pattern(dep) == rel_norm)
}

fn expand_workspace_members(
    ws_disk_dir: &Utf8Path,
    members: &[String],
    excludes: &[String],
) -> Vec<String> {
    let norm_excludes: Vec<String> = excludes.iter().map(|e| normalize_pattern(e)).collect();
    let mut results = Vec::new();
    for raw_member in members {
        let pattern = normalize_pattern(raw_member);
        if pattern.is_empty() {
            continue;
        }
        if !has_glob_meta(&pattern) {
            if !is_excluded(&pattern, &norm_excludes) {
                results.push(pattern);
            }
            continue;
        }
        for matched in expand_glob_dirs(ws_disk_dir, &pattern) {
            if !is_excluded(&matched, &norm_excludes) {
                results.push(matched);
            }
        }
    }
    results
}

fn normalize_pattern(raw: &str) -> String {
    let mut normalized = raw.replace('\\', "/");
    while let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_owned();
    }
    while normalized.ends_with('/') && normalized.len() > 1 {
        normalized.pop();
    }
    normalized
}

fn has_glob_meta(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

fn is_excluded(rel_path: &str, excludes: &[String]) -> bool {
    let segments: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    for exclude in excludes {
        if exclude.is_empty() {
            continue;
        }
        if glob_match_path(exclude, rel_path) {
            return true;
        }
        // Cargo excludes directories along with every descendant beneath them.
        for prefix_len in 1..segments.len() {
            let prefix = segments[..prefix_len].join("/");
            if glob_match_path(exclude, &prefix) {
                return true;
            }
        }
    }
    false
}

fn expand_glob_dirs(base_dir: &Utf8Path, pattern: &str) -> Vec<String> {
    let segments: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let leading_parents = segments.iter().take_while(|&&s| s == "..").count();
    let Some(walk_root) = ancestor_path(base_dir, leading_parents) else {
        return Vec::new();
    };
    let rest = &segments[leading_parents..];
    let mut prefix: Vec<String> = vec!["..".to_owned(); leading_parents];
    let mut results = Vec::new();
    walk_glob_segments(walk_root, rest, &mut prefix, &mut results);
    results.sort();
    results.dedup();
    results
}

fn walk_glob_segments(
    current_dir: &Utf8Path,
    segments: &[&str],
    prefix: &mut Vec<String>,
    results: &mut Vec<String>,
) {
    let Some((&first, rest)) = segments.split_first() else {
        if current_dir.join("Cargo.toml").is_file() {
            results.push(prefix.join("/"));
        }
        return;
    };

    if first == "**" {
        // Match zero directories.
        walk_glob_segments(current_dir, rest, prefix, results);
        // Match one or more subdirectories.
        for child_name in list_subdirs(current_dir, true) {
            prefix.push(child_name.clone());
            walk_glob_segments(&current_dir.join(&child_name), segments, prefix, results);
            prefix.pop();
        }
    } else if !has_glob_meta(first) {
        let next = current_dir.join(first);
        if next.is_dir() {
            prefix.push(first.to_owned());
            walk_glob_segments(&next, rest, prefix, results);
            prefix.pop();
        }
    } else {
        for child_name in list_subdirs(current_dir, true) {
            if glob_match_segment(first, &child_name) {
                prefix.push(child_name.clone());
                walk_glob_segments(&current_dir.join(&child_name), rest, prefix, results);
                prefix.pop();
            }
        }
    }
}

fn list_subdirs(dir: &Utf8Path, skip_ignored_dirs: bool) -> Vec<String> {
    let Ok(entries) = fs_err::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        if skip_ignored_dirs && matches!(name.as_str(), ".git" | ".jj" | "target" | "node_modules")
        {
            continue;
        }
        names.push(name);
    }
    names.sort();
    names
}

fn glob_match_path(pattern: &str, candidate: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let candidate_segments: Vec<&str> = candidate.split('/').filter(|s| !s.is_empty()).collect();
    glob_match_path_segments(&pattern_segments, &candidate_segments)
}

fn glob_match_path_segments(pattern: &[&str], candidate: &[&str]) -> bool {
    match (pattern.split_first(), candidate.split_first()) {
        (None, None) => true,
        (Some((&"**", rest_pattern)), _) => {
            glob_match_path_segments(rest_pattern, candidate)
                || (!candidate.is_empty() && glob_match_path_segments(pattern, &candidate[1..]))
        }
        (Some((&p, rest_pattern)), Some((&s, rest_candidate))) => {
            glob_match_segment(p, s) && glob_match_path_segments(rest_pattern, rest_candidate)
        }
        _ => false,
    }
}

fn glob_match_segment(pattern: &str, candidate: &str) -> bool {
    let pattern_chars: Vec<char> = pattern.chars().collect();
    let candidate_chars: Vec<char> = candidate.chars().collect();
    glob_match_chars(&pattern_chars, &candidate_chars)
}

fn glob_match_chars(pat: &[char], txt: &[char]) -> bool {
    match (pat.first(), txt.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            glob_match_chars(&pat[1..], txt)
                || (!txt.is_empty() && glob_match_chars(pat, &txt[1..]))
        }
        (Some('?'), Some(_)) => glob_match_chars(&pat[1..], &txt[1..]),
        (Some('['), Some(&ch)) => {
            if let Some((matched, rest_pat)) = match_char_class(&pat[1..], ch) {
                matched && glob_match_chars(rest_pat, &txt[1..])
            } else {
                ch == '[' && glob_match_chars(&pat[1..], &txt[1..])
            }
        }
        (Some(&p), Some(&t)) if p == t => glob_match_chars(&pat[1..], &txt[1..]),
        _ => false,
    }
}

fn match_char_class(pat: &[char], ch: char) -> Option<(bool, &[char])> {
    let (negated, mut idx) = match pat.first() {
        Some('!' | '^') => (true, 1),
        Some(_) => (false, 0),
        None => return None,
    };
    let mut matched = false;
    let start = idx;
    while idx < pat.len() {
        if pat[idx] == ']' && idx > start {
            return Some((matched ^ negated, &pat[idx + 1..]));
        }
        if idx + 2 < pat.len() && pat[idx + 1] == '-' && pat[idx + 2] != ']' {
            if ch >= pat[idx] && ch <= pat[idx + 2] {
                matched = true;
            }
            idx += 3;
        } else {
            if ch == pat[idx] {
                matched = true;
            }
            idx += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_utils::Utf8TempDir;
    use crate::test_utils::write_package;

    #[test]
    fn glob_matching_handles_wildcards_classes_and_double_star() {
        assert!(glob_match_path("backend/*", "backend/umbriel"));
        assert!(!glob_match_path("backend/*", "backend/umbriel/sub"));
        assert!(glob_match_path("crates/umbriel-*", "crates/umbriel-client"));
        assert!(!glob_match_path("crates/umbriel-*", "crates/tracking"));
        assert!(glob_match_path("crates/**/foo", "crates/foo"));
        assert!(glob_match_path("crates/**/foo", "crates/a/b/foo"));
        assert!(glob_match_path("a?c", "abc"));
        assert!(glob_match_path("[a-c]x", "bx"));
        assert!(!glob_match_path("[!a-c]x", "bx"));
        assert!(glob_match_path("[!a-c]x", "dx"));
    }

    #[test]
    fn discovers_direct_and_transitive_sibling_dependencies() {
        let root = Utf8TempDir::new().unwrap();
        let workspace = root.path().join("src");
        let app_repo = workspace.join("app");
        let direct = workspace.join("direct-dep");
        let mid_ws = workspace.join("mid-ws");
        let transitive = workspace.join("transitive-ws");

        fs_err::create_dir_all(&app_repo).unwrap();
        fs_err::write(
            app_repo.join("Cargo.toml"),
            r#"[workspace]
members = ["cli"]
resolver = "3"

[workspace.dependencies]
direct-dep = { path = "../direct-dep", version = "0.1.0" }
mid-api = { path = "../mid-ws/interface/api", version = "0.1.0" }
"#,
        )
        .unwrap();
        write_package(
            &app_repo.join("cli"),
            "cli",
            "0.1.0",
            "[dependencies]\ndirect-dep.workspace = true\nmid-api.workspace = true\n",
        );

        write_package(&direct, "direct-dep", "0.1.0", "");

        fs_err::create_dir_all(&mid_ws).unwrap();
        fs_err::write(
            mid_ws.join("Cargo.toml"),
            "[workspace]\nmembers = [\"interface/*\", \"backend/*\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        write_package(&mid_ws.join("interface/api"), "mid-api", "0.1.0", "");
        write_package(
            &mid_ws.join("backend/driver"),
            "mid-driver",
            "0.1.0",
            "[dependencies]\ntrans-leaf = { path = \"../../../transitive-ws/crates/leaf\" }\n",
        );

        fs_err::create_dir_all(&transitive).unwrap();
        fs_err::write(
            transitive.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        write_package(&transitive.join("crates/leaf"), "trans-leaf", "0.1.0", "");

        let plan = ExternalPathPlan::discover(&app_repo, &app_repo, None);
        assert_eq!(plan.max_up, 1);
        let keys: Vec<(usize, String)> = plan.links.keys().cloned().collect();
        assert_eq!(
            keys,
            vec![
                (1, "direct-dep".to_owned()),
                (1, "mid-ws".to_owned()),
                (1, "transitive-ws".to_owned()),
            ]
        );
    }

    #[test]
    fn discovers_multi_level_parent_escape_and_simplifies_reentry() {
        let root = Utf8TempDir::new().unwrap();
        let org_a = root.path().join("org-a");
        let org_b = root.path().join("org-b");
        let repo = org_a.join("my-repo");
        let sibling = org_a.join("sibling");
        let other_org_dep = org_b.join("deep-dep");

        write_package(&sibling, "sibling", "0.1.0", "");
        write_package(&other_org_dep, "deep-dep", "0.1.0", "");
        write_package(
            &repo,
            "my-repo",
            "0.1.0",
            "[dependencies]\nsibling = { path = \"../../org-a/sibling\" }\ndeep-dep = { path = \"../../org-b/deep-dep\" }\n",
        );

        let plan = ExternalPathPlan::discover(&repo, &repo, None);
        assert_eq!(plan.max_up, 2);
        assert_eq!(plan.required_depth(&repo), 2);
        let keys: Vec<(usize, String)> = plan.links.keys().cloned().collect();
        assert_eq!(
            keys,
            vec![(1, "sibling".to_owned()), (2, "org-b".to_owned())]
        );

        // Materialize in a temp dir at depth 2 and verify Cargo resolves both.
        let temp = Utf8TempDir::new().unwrap();
        let copy_parent =
            prepare_checkout_parent(temp.path(), &repo, plan.required_depth(&repo)).unwrap();
        crate::copy_dir::copy_dir(&repo, &copy_parent).unwrap();
        let temp_checkout = copy_parent.join("my-repo");
        plan.materialize(&temp_checkout, temp.path());

        let metadata = cargo_utils::cargo_metadata_command()
            .current_dir(&temp_checkout)
            .no_deps()
            .manifest_path(temp_checkout.join("Cargo.toml"))
            .exec()
            .unwrap();
        assert_eq!(metadata.workspace_packages().len(), 1);

        // Dropping temp dir leaves real external directories untouched.
        drop(temp);
        assert!(sibling.join("Cargo.toml").is_file());
        assert!(other_org_dep.join("Cargo.toml").is_file());
    }

    #[test]
    fn skips_missing_external_targets_without_error() {
        let root = Utf8TempDir::new().unwrap();
        let workspace = root.path().join("src");
        let repo = workspace.join("app");
        let existing = workspace.join("existing");
        write_package(&existing, "existing", "0.1.0", "");
        write_package(
            &repo,
            "app",
            "0.1.0",
            r#"[dependencies]
existing = { path = "../existing" }
[target.'cfg(target_os = "never")'.dependencies]
ghost = { path = "../../missing-dir/ghost" }
"#,
        );

        let plan = ExternalPathPlan::discover(&repo, &repo, None);
        assert_eq!(plan.max_up, 1);
        let keys: Vec<(usize, String)> = plan.links.keys().cloned().collect();
        assert_eq!(keys, vec![(1, "existing".to_owned())]);
    }
}
