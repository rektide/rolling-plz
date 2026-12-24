use crate::command::git::{GitRepo, GitWorkTree};
use crate::external_paths::{self, ExternalPathPlan};
use crate::registry_packages::{PackagesCollection, RegistryPackage, ReleasedWorkspace};
use crate::release_regex;
use crate::tera::default_tag_name_template;
use crate::tmp_repo::TempRepo;
use crate::update_request::UpdateRequest;
use crate::updater::Updater;
use crate::{
    PackagesUpdate, Project,
    changelog_parser::{self, ChangelogRelease},
    copy_dir::copy_dir,
    fs_utils::{Utf8TempDir, strip_prefix, to_utf8_path},
    package_path::manifest_dir,
    registry_packages::{self},
    semver_check::SemverCheck,
};
use anyhow::Context;
use cargo_metadata::TargetKind;
use cargo_metadata::{
    Metadata, Package,
    camino::{Utf8Path, Utf8PathBuf},
    semver::Version,
};
use chrono::NaiveDate;
use std::collections::{BTreeMap, btree_map::Entry};
use std::path::PathBuf;
use std::sync::Arc;
use toml_edit::TableLike;
use tracing::{debug, info, instrument, trace};

// Used to indicate that this is a dummy commit with no corresponding ID available.
// It should be at least 7 characters long to avoid a panic in git-cliff
// (Git-cliff assumes it's a valid commit ID).
pub(crate) const NO_COMMIT_ID: &str = "0000000";

#[derive(Debug, Clone)]
pub struct ReleaseMetadata {
    /// Template for the git tag created by release-plz.
    pub tag_name_template: Option<String>,
    /// Template for the git release name created by release-plz.
    pub release_name_template: Option<String>,
}

pub trait ReleaseMetadataBuilder {
    fn get_release_metadata(&self, package_name: &str) -> Option<ReleaseMetadata>;
}

#[derive(Debug, Clone, Default)]
pub struct ChangelogRequest {
    /// When the new release is published. If unspecified, current date is used.
    pub release_date: Option<NaiveDate>,
    pub changelog_config: Option<git_cliff_core::config::Config>,
}

impl ReleaseMetadataBuilder for UpdateRequest {
    fn get_release_metadata(&self, package_name: &str) -> Option<ReleaseMetadata> {
        let config = self.get_package_config(package_name);
        config.generic.release.then(|| ReleaseMetadata {
            tag_name_template: config.generic.tag_name_template.clone(),
            release_name_template: None,
        })
    }
}

/// Create a temporary worktree and its associated repo.
///
/// If using the CLI, working in a worktree is the same as working in a repo, but in git2 they are
/// considered different objects with different methods so we return both. The drop order for these
/// doesn't actually matter, because the repo will become invalid when the worktree drops. But we
/// typically want to drop the repo first just to avoid the possibility of someone using an invalid
/// repo.
#[cfg(test)]
fn get_temp_worktree_and_repo(
    original_repo: &mut GitRepo,
    package_name: &str,
) -> anyhow::Result<(GitRepo, GitWorkTree)> {
    get_temp_worktree_and_repo_nested(original_repo, package_name, None, 1)
}

fn get_temp_worktree_and_repo_nested(
    original_repo: &mut GitRepo,
    package_name: &str,
    original_root: Option<&Utf8Path>,
    depth: usize,
) -> anyhow::Result<(GitRepo, GitWorkTree)> {
    // make a worktree for the package
    let worktree = original_repo
        .temp_worktree_nested(Some(package_name), package_name, original_root, depth)
        .context("build worktree for package")?;

    // create repo at new worktree
    // git2 worktrees don't really contain any functionality, so we have to create a repo
    // using that path
    let repo = GitRepo::open(worktree.path()).context("open repo for package")?;

    Ok((repo, worktree))
}

/// Check out `release_commit` into a temporary worktree and materialize symlinks
/// beside the worktree for any out-of-repo relative path dependencies (direct or
/// transitive) resolved relative to `original_repo_dir`.
fn checkout_reconstructed_worktree(
    unreleased_project_repo: &mut GitRepo,
    package_name: &str,
    release_commit: &str,
    original_repo_dir: &Utf8Path,
    manifest_rel_dir: Option<&Utf8Path>,
) -> anyhow::Result<GitWorkTree> {
    let (mut repo, worktree) = get_temp_worktree_and_repo_nested(
        unreleased_project_repo,
        package_name,
        Some(original_repo_dir),
        1,
    )
    .context("get worktree and repo for package")?;

    repo.checkout_commit(release_commit)
        .context("checkout release commit for package")?;

    let plan = ExternalPathPlan::discover(
        to_utf8_path(worktree.path())?,
        original_repo_dir,
        manifest_rel_dir,
    );
    let required_depth = plan.required_depth(original_repo_dir);

    let worktree = if required_depth > 1 {
        // Drop the initial shallow worktree before creating a nested one deep enough
        // to host multi-level `../../` parent links inside the temporary directory.
        drop(repo);
        drop(worktree);
        let (mut nested_repo, nested_worktree) = get_temp_worktree_and_repo_nested(
            unreleased_project_repo,
            package_name,
            Some(original_repo_dir),
            required_depth,
        )
        .context("get nested worktree and repo for package")?;
        nested_repo
            .checkout_commit(release_commit)
            .context("checkout release commit for package")?;
        drop(nested_repo);
        nested_worktree
    } else {
        drop(repo);
        worktree
    };

    plan.materialize(to_utf8_path(worktree.path())?, worktree.temp_base()?);
    Ok(worktree)
}

struct ReconstructedWorkspace {
    /// Kept alive because the metadata paths point into the worktree, which is
    /// cleaned up on drop.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "kept alive to preserve the worktree until drop")
    )]
    worktree: GitWorkTree,
    released: Arc<ReleasedWorkspace>,
}

impl ReconstructedWorkspace {
    fn new(
        worktree: GitWorkTree,
        commit: String,
        manifest_rel_dir: Option<&Utf8Path>,
    ) -> anyhow::Result<Self> {
        let worktree_root = to_utf8_path(worktree.path())?;
        let manifest_dir = match manifest_rel_dir {
            Some(rel) if !rel.as_str().is_empty() => worktree_root.join(rel),
            _ => worktree_root.to_path_buf(),
        };
        let manifest = manifest_dir.join("Cargo.toml");
        // Cargo discovers configuration from its working directory, not --manifest-path.
        let metadata = cargo_utils::cargo_metadata_command()
            .current_dir(&manifest_dir)
            .no_deps()
            .manifest_path(&manifest)
            .exec()
            .context("get cargo metadata for worktree")?;
        // Snapshot the committed lockfile before any other cargo command runs in the worktree.
        let released = ReleasedWorkspace::new(metadata, commit)?;
        Ok(Self {
            worktree,
            released: Arc::new(released),
        })
    }

    fn package(&self, package_name: &str) -> anyhow::Result<Package> {
        cargo_utils::workspace_package(&self.released.metadata, package_name).cloned()
    }
}

/// Process a single `git_only` package: find its release tag and commit, reconstruct
/// the workspace if it hasn't already been reconstructed, and return the package metadata.
///
/// Returns `None` if no release tag is found (package will be treated as initial release).
#[instrument(skip_all, fields(package_name = %package.name))]
fn process_git_only_package(
    package: &Package,
    unreleased_project_repo: &mut GitRepo,
    original_repo_dir: &Utf8Path,
    manifest_rel_dir: Option<&Utf8Path>,
    input: &UpdateRequest,
    is_multi_package: bool,
    reconstructed_workspaces: &mut BTreeMap<String, ReconstructedWorkspace>,
) -> anyhow::Result<Option<RegistryPackage>> {
    // Get the release tag template, falling back to default based on project structure
    let template = input
        .get_package_tag_name(&package.name)
        .unwrap_or_else(|| default_tag_name_template(is_multi_package));

    let release_regex =
        release_regex::get_release_regex(&template, &package.name).context("get release regex")?;
    debug!(
        "looking for tags matching pattern: {}",
        release_regex.to_string()
    );

    let Some((release_tag, version)) = unreleased_project_repo
        .get_release_tag(&release_regex, &package.name)
        .context("get release tag")?
    else {
        info!(
            "No release tag found matching pattern `{release_regex}`. \
             Package {} will be treated as initial release.",
            package.name
        );
        return Ok(None);
    };

    info!(
        "Latest release of package {}: tag `{release_tag}` (version {version})",
        package.name
    );

    // Get the commit associated with the release tag
    let release_commit = unreleased_project_repo
        .get_tag_commit(&release_tag)
        .context("get release tag commit")?;

    let workspace = match reconstructed_workspaces.entry(release_commit.clone()) {
        Entry::Occupied(entry) => {
            debug!(
                "Reusing workspace sources at commit {release_commit} for package {}",
                package.name
            );
            entry.into_mut()
        }
        Entry::Vacant(entry) => {
            let worktree = checkout_reconstructed_worktree(
                unreleased_project_repo,
                &package.name,
                &release_commit,
                original_repo_dir,
                manifest_rel_dir,
            )?;

            // Keep the original manifests and path dependencies. Creating archives would
            // require registry versions even for dependencies that will never be published.
            debug!("Reconstructing workspace sources at commit {release_commit}");
            entry.insert(ReconstructedWorkspace::new(
                worktree,
                release_commit.clone(),
                manifest_rel_dir,
            )?)
        }
    };

    // Metadata paths point into the cached worktree. Any error aborts collection and drops
    // all reconstructed workspaces, so an unusable artifact cannot be reused.
    let single_package = workspace.package(&package.name)?;

    let registry_package = RegistryPackage::new(single_package, Some(release_commit))
        .with_released_workspace(Arc::clone(&workspace.released));
    Ok(Some(registry_package))
}

/// Determine next version of packages.
///
/// Returns:
/// - Any packages that need to be updated
/// - A temporary repository, i.e. an isolated copy of the repository used for git operations
#[instrument(skip_all)]
pub async fn next_versions(input: &UpdateRequest) -> anyhow::Result<(PackagesUpdate, TempRepo)> {
    let overrides = input.packages_config().overridden_packages();
    let local_project = Project::new(
        input.local_manifest(),
        input.single_package(),
        &overrides,
        input.cargo_metadata(),
        input,
    )?;
    let updater = Updater {
        project: &local_project,
        req: input,
    };

    // Separate packages based on per-package git_only configuration
    let workspace_packages = input.cargo_metadata().workspace_packages();
    let (git_only_packages, registry_packages_list): (Vec<_>, Vec<_>) = workspace_packages
        .iter()
        .partition(|p| input.should_use_git_only(&p.name));

    let is_multi_package = local_project.contains_multiple_releasable_packages();

    // Resolve the real repository root on disk (which differs from `local_project.root()`
    // when `release-pr` runs `update` inside an intermediate temporary copy) so out-of-repo
    // relative path dependencies always resolve against the user's real checkout.
    let real_project_root =
        root_repo_path_from_manifest_dir(&input.cargo_metadata().workspace_root)
            .unwrap_or_else(|_| local_project.root().to_path_buf());
    let manifest_rel_dir =
        external_paths::manifest_relative_dir(local_project.root(), local_project.manifest_dir());

    // Create a temporary isolated repository for git operations before any git_only
    // reconstruction so that worktrees and tag reads never touch the user's real repo
    // and work seamlessly for non-colocated jj workspaces.
    let repository = local_project
        .get_repo_with_remote_and_origin(input.git_remote(), &real_project_root)
        .context("failed to determine local project repository")?;

    // Process git_only packages (version determined from git tags).
    // Worktrees must be kept alive until we're done with the packages.
    let (mut all_packages, _worktrees) = collect_git_only_packages(
        git_only_packages,
        repository.repo.directory(),
        &real_project_root,
        manifest_rel_dir.as_deref(),
        input,
        is_multi_package,
    )?;

    // Process registry packages (version determined from registry)
    let (registry_pkgs, registry_collection) = collect_registry_packages(
        registry_packages_list,
        &local_project.publishable_packages(),
        input,
    )
    .await?;
    all_packages.extend(registry_pkgs);

    // NOTE: We reuse registry_collection here instead of instantiating a new object
    // because otherwise the temp dir contained within it gets dropped and cleaned up.
    let release_packages = registry_collection.with_packages(all_packages);

    let repo_is_clean_result = repository.repo.is_clean();
    if !input.allow_dirty() {
        if let Err(err) = repo_is_clean_result {
            if repository.jj.is_some() {
                return Err(err.context(
                    "the jj working copy (`@`) has uncommitted changes; \
                     run `jj commit` or `jj new`, or pass `--allow-dirty`",
                ));
            }
            return Err(err);
        }
    } else if repo_is_clean_result.is_err() {
        // Stash uncommitted changes so we can freely check out other commits.
        // This function runs inside a temporary repository, so this has no
        // effects on the original repository of the user.
        repository.repo.git(&[
            "stash",
            "push",
            "--include-untracked",
            "-m",
            "uncommitted changes stashed by release-plz",
        ])?;
    }

    let packages_to_update = updater
        .packages_to_update(&release_packages, &repository, input.local_manifest())
        .await?;
    Ok((packages_to_update, repository))
}

/// Process all `git_only` packages and return their metadata.
///
/// Returns:
/// - A map of package name to `RegistryPackage`
/// - A list of worktrees that must be kept alive until we're done with the packages
fn collect_git_only_packages(
    git_only_packages: Vec<&Package>,
    repo_dir: &Utf8Path,
    original_repo_dir: &Utf8Path,
    manifest_rel_dir: Option<&Utf8Path>,
    input: &UpdateRequest,
    is_multi_package: bool,
) -> anyhow::Result<(
    BTreeMap<String, RegistryPackage>,
    Vec<ReconstructedWorkspace>,
)> {
    if git_only_packages.is_empty() {
        return Ok((BTreeMap::new(), Vec::new()));
    }

    debug!(
        "Processing {} packages in git_only mode",
        git_only_packages.len()
    );

    let mut all_packages = BTreeMap::new();
    // NOTE: We need to prevent the worktrees from being dropped because their Drop
    // implementation cleans up the worktrees.
    // See the note on the custom worktree Drop impl for more details.
    // Packages released at the same commit share one reconstructed workspace: all other
    // reconstruction inputs (repository, manifest, Cargo config) are fixed for this invocation.
    let mut reconstructed_workspaces = BTreeMap::new();

    let mut unreleased_project_repo =
        GitRepo::open(repo_dir).context("create unreleased repo for spinning worktrees")?;

    for package in git_only_packages {
        if let Some(registry_package) = process_git_only_package(
            package,
            &mut unreleased_project_repo,
            original_repo_dir,
            manifest_rel_dir,
            input,
            is_multi_package,
            &mut reconstructed_workspaces,
        )? {
            all_packages.insert(registry_package.package.name.to_string(), registry_package);
        }
    }

    Ok((
        all_packages,
        reconstructed_workspaces.into_values().collect(),
    ))
}

/// Fetch packages from the registry and return their metadata.
///
/// Returns:
/// - A map of package name to `RegistryPackage`
/// - The `PackagesCollection` (must be kept alive because it owns the temp dir)
async fn collect_registry_packages(
    registry_packages_list: Vec<&Package>,
    publishable_packages: &[&Package],
    input: &UpdateRequest,
) -> anyhow::Result<(BTreeMap<String, RegistryPackage>, PackagesCollection)> {
    if registry_packages_list.is_empty() {
        return Ok((BTreeMap::new(), PackagesCollection::default()));
    }

    debug!(
        "Processing {} packages from registry",
        registry_packages_list.len()
    );

    // Filter to only publishable packages
    let publishable_registry_packages: Vec<&Package> = registry_packages_list
        .into_iter()
        .filter(|p| {
            publishable_packages
                .iter()
                .any(|pub_pkg| pub_pkg.name == p.name)
        })
        .collect();

    if publishable_registry_packages.is_empty() {
        return Ok((BTreeMap::new(), PackagesCollection::default()));
    }

    // Retrieve the latest published version of the packages.
    // Release-plz will compare the registry packages with the local packages
    // to determine the new commits.
    let registry_packages = registry_packages::get_registry_packages(
        input.registry_manifest(),
        &publishable_registry_packages,
        input.registry(),
    )
    .await?;

    let mut all_packages = BTreeMap::new();
    for package_name in publishable_registry_packages.iter().map(|p| &p.name) {
        if let Some(reg_pkg) = registry_packages.get_registry_package(package_name) {
            all_packages.insert(
                package_name.to_string(),
                RegistryPackage::new(
                    reg_pkg.package.clone(),
                    reg_pkg
                        .published_at_sha1()
                        .map(std::string::ToString::to_string),
                ),
            );
        }
    }

    Ok((all_packages, registry_packages))
}

pub fn root_repo_path(local_manifest: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
    let manifest_dir = manifest_dir(local_manifest)?;
    root_repo_path_from_manifest_dir(manifest_dir)
}

pub fn root_repo_path_from_manifest_dir(manifest_dir: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
    if let Some(jj) = crate::jj::discover_jj_workspace(manifest_dir)? {
        return Ok(jj.workspace_root);
    }
    let root = git_cmd::git_in_dir(manifest_dir, &["rev-parse", "--show-toplevel"])?;
    Ok(Utf8PathBuf::from(root))
}

pub fn new_manifest_dir_path(
    old_project_root: &Utf8Path,
    old_manifest_dir: &Utf8Path,
    new_project_root: &Utf8Path,
) -> anyhow::Result<Utf8PathBuf> {
    let parent_root = old_project_root.parent().unwrap_or(old_project_root);
    let relative_manifest_dir = strip_prefix(old_manifest_dir, parent_root)
        .context("cannot strip prefix for manifest dir")?;
    Ok(new_project_root.join(relative_manifest_dir))
}

#[derive(Debug, Clone)]
pub struct UpdateResult {
    /// Next version of the package.
    pub version: Version,
    /// New changelog.
    pub changelog: Option<String>,
    pub semver_check: SemverCheck,
    pub new_changelog_entry: Option<String>,
    /// The last released/published version from the registry.
    /// This is set when the local version was already bumped (higher than registry version)
    /// or only differs from it in build metadata.
    /// Used to generate correct version transitions in PR body (e.g., "0.1.0 -> 0.2.0")
    /// instead of just showing "0.2.0" when `previous_version == next_version`.
    pub registry_version: Option<Version>,
}

impl UpdateResult {
    pub fn last_changes(&self) -> anyhow::Result<Option<ChangelogRelease>> {
        match &self.changelog {
            Some(c) => changelog_parser::last_release_from_str(c),
            None => Ok(None),
        }
    }
}

pub fn workspace_packages(metadata: &Metadata) -> anyhow::Result<Vec<Package>> {
    cargo_utils::workspace_members(metadata).map(std::iter::Iterator::collect)
}

pub fn publishable_packages_from_manifest(
    manifest: impl AsRef<Utf8Path>,
) -> anyhow::Result<Vec<Package>> {
    let metadata = cargo_utils::get_manifest_metadata(manifest.as_ref())?;
    cargo_utils::workspace_members(&metadata)
        .map(|members| members.filter(Publishable::is_publishable).collect())
}

pub trait Publishable {
    fn is_publishable(&self) -> bool;
}

impl Publishable for Package {
    /// Return true if the package can be published to at least one register (e.g. crates.io).
    fn is_publishable(&self) -> bool {
        let res = if let Some(publish) = &self.publish {
            // `publish.is_empty()` is:
            // - true: when `publish` in Cargo.toml is `[]` or `false`.
            // - false: when the package can be published only to certain registries.
            //          E.g. when `publish` in Cargo.toml is `["my-reg"]` or `true`.
            !publish.is_empty()
        } else {
            // If it's not an example, the package can be published anywhere
            !is_example_package(self)
        };
        trace!("package {} is publishable: {res}", self.name);
        res
    }
}

/// Whether the package takes part in a release.
pub(crate) fn takes_part_in_release(package: &Package, git_only: bool) -> bool {
    package.is_publishable() || (git_only && !is_unpublished_example(package))
}

/// An example-only package that doesn't set `publish` is not a crate anyone depends on,
/// so it never takes part in a release, not even in git-only mode.
/// Setting `publish` explicitly opts the package in.
fn is_unpublished_example(package: &Package) -> bool {
    package.publish.is_none() && is_example_package(package)
}

/// Whether all the targets of the package are examples.
fn is_example_package(package: &Package) -> bool {
    package
        .targets
        .iter()
        .all(|t| t.kind == [TargetKind::Example])
}

pub fn copy_to_temp_dir(target: &Utf8Path) -> anyhow::Result<Utf8TempDir> {
    let tmp_dir = Utf8TempDir::new().context("cannot create temporary directory")?;
    copy_dir(target, tmp_dir.path())
        .with_context(|| format!("cannot copy directory {target:?} to {tmp_dir:?}"))?;
    Ok(tmp_dir)
}

/// Check if `dependency` (contained in the Cargo.toml at `dependency_package_dir`) refers
/// to the package at `package_dir`.
/// I.e. if the absolute path of the dependency is the same as the absolute path of the package.
pub(crate) fn is_dependency_referred_to_package(
    dependency: &dyn TableLike,
    package_dir: &Utf8Path,
    dependency_package_dir: &Utf8Path,
) -> bool {
    canonicalized_path(dependency, package_dir)
        .is_some_and(|dep_path| dep_path == dependency_package_dir)
}

/// Dependencies are expressed as relative paths in the Cargo.toml file.
/// This function returns the absolute path of the dependency.
///
/// ## Args
///
/// - `package_dir`: directory containing the Cargo.toml where the dependency is listed
/// - `dependency`: entry of the Cargo.toml
fn canonicalized_path(dependency: &dyn TableLike, package_dir: &Utf8Path) -> Option<PathBuf> {
    dependency
        .get("path")
        .and_then(|i| i.as_str())
        .and_then(|relpath| dunce::canonicalize(package_dir.join(relpath)).ok())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::test_utils::{package_manifest, write_package};
    use fake_package::FakePackage;

    #[test]
    fn packages_taking_part_in_a_release() {
        let lib = FakePackage::new("pkg").with_targets(&["lib"]);
        let private_lib = lib.clone().unpublishable();
        let example = FakePackage::new("pkg").with_targets(&["example"]);
        let published_example = example.clone().with_publish(Some(vec!["my-reg".into()]));

        // (name, package, released in registry mode, released in git-only mode)
        for (name, package, registry, git_only) in [
            ("lib", lib, true, true),
            ("private lib", private_lib, false, true),
            // Without `publish`, an example-only package is never a release candidate.
            ("example", example, false, false),
            // With `publish`, the user asked for it to be published (see the FAQ).
            ("published example", published_example, true, true),
        ] {
            let package = cargo_metadata::Package::from(package);
            assert_eq!(
                super::takes_part_in_release(&package, false),
                registry,
                "{name} in registry mode"
            );
            assert_eq!(
                super::takes_part_in_release(&package, true),
                git_only,
                "{name} in git-only mode"
            );
        }
    }

    #[test]
    fn git_only_reconstruction_uses_historical_cargo_config() {
        let root = crate::fs_utils::Utf8TempDir::new().unwrap();
        let repo = git_cmd::Repo::init(root.path());
        fs_err::create_dir(root.path().join(".cargo")).unwrap();
        let manifest = root.path().join("Cargo.toml");
        write_package(
            root.path(),
            "app",
            "0.1.0",
            "[dependencies]\ndep = { version = \"1\", registry = \"historical\" }\n",
        );
        let config = root.path().join(".cargo/config.toml");
        fs_err::write(
            &config,
            "[registries.historical]\nindex = \"sparse+https://example.com/index/\"\n",
        )
        .unwrap();
        repo.add_all_and_commit("initial release").unwrap();
        repo.tag("v0.1.0", "initial release").unwrap();

        // The current checkout no longer knows the registry used by the old release.
        fs_err::write(&manifest, package_manifest("app", "0.1.0", "")).unwrap();
        fs_err::remove_file(config).unwrap();
        repo.add_all_and_commit("remove obsolete registry dependency")
            .unwrap();
        let metadata = cargo_utils::get_manifest_metadata(&manifest).unwrap();
        let request = super::UpdateRequest::new(metadata.clone()).unwrap();
        let (packages, _workspaces) = super::collect_git_only_packages(
            metadata.workspace_packages(),
            repo.directory(),
            repo.directory(),
            None,
            &request,
            false,
        )
        .unwrap();
        assert_eq!(packages["app"].package.dependencies[0].name, "dep");
    }

    #[test]
    fn git_only_packages_share_released_workspace_metadata() {
        // Create a two-package workspace with a known lockfile to snapshot at release time.
        let root = crate::fs_utils::Utf8TempDir::new().unwrap();
        let repo = git_cmd::Repo::init(root.path());
        fs_err::write(
            root.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"one\", \"two\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        for name in ["one", "two"] {
            write_package(&root.path().join(name), name, "0.1.0", "");
        }
        let lockfile = "version = 4\n\n[[package]]\nname = \"one\"\nversion = \"0.1.0\"\n\n\
             [[package]]\nname = \"two\"\nversion = \"0.1.0\"\n";
        fs_err::write(root.path().join("Cargo.lock"), lockfile).unwrap();
        repo.add_all_and_commit("initial workspace").unwrap();
        // Separate package tags point to the same commit, allowing workspace reuse.
        for name in ["one", "two"] {
            repo.tag(&format!("{name}-v0.1.0"), "initial release")
                .unwrap();
        }
        let release_commit = repo.current_commit_hash().unwrap();

        // Advance one package so reconstruction must read the release, not the current checkout.
        let manifest = root.path().join("one/Cargo.toml");
        let contents = fs_err::read_to_string(&manifest).unwrap();
        fs_err::write(&manifest, contents.replace("0.1.0", "0.2.0")).unwrap();
        repo.add_all_and_commit("update current version").unwrap();

        // Keep the returned workspaces alive while inspecting paths in their worktrees.
        let metadata = cargo_utils::get_manifest_metadata(&root.path().join("Cargo.toml")).unwrap();
        let request = super::UpdateRequest::new(metadata.clone()).unwrap();
        let (packages, workspaces) = super::collect_git_only_packages(
            metadata.workspace_packages(),
            repo.directory(),
            repo.directory(),
            None,
            &request,
            true,
        )
        .unwrap();
        // Both packages were released at the same commit, so one worktree serves both.
        assert_eq!(workspaces.len(), 1);
        let one = &packages["one"];
        let two = &packages["two"];
        // Package metadata reflects the tagged version and points to files that still exist.
        assert_eq!(one.package.version.to_string(), "0.1.0");
        assert!(one.package.manifest_path.is_file());
        assert!(two.package.manifest_path.is_file());
        // Both packages share the same metadata allocation for the released workspace.
        let released = one.released_workspace().unwrap();
        assert!(std::ptr::eq(released, two.released_workspace().unwrap()));
        assert_eq!(released.commit, release_commit);
        // The lockfile committed at the release is captured with the workspace.
        assert!(released.lockfile().is_some());
    }

    #[test]
    fn git_only_reconstructs_package_without_running_build_script() {
        let root = tempfile::tempdir().unwrap();
        let repo = git_cmd::Repo::init(root.path());
        fs_err::create_dir(root.path().join("src")).unwrap();
        fs_err::write(
            root.path().join("Cargo.toml"),
            r#"[package]
name = "non-verifiable"
version = "0.1.0"
edition = "2024"
exclude = ["excluded.txt"]
"#,
        )
        .unwrap();
        fs_err::write(root.path().join("src/lib.rs"), "pub fn example() {}\n").unwrap();
        fs_err::write(root.path().join("excluded.txt"), "not packaged").unwrap();
        fs_err::write(
            root.path().join("build.rs"),
            r#"fn main() {
    std::fs::write("generated.txt", "outside OUT_DIR").unwrap();
}
"#,
        )
        .unwrap();
        repo.add_all_and_commit("initial package").unwrap();

        let mut original = super::GitRepo::open(root.path()).unwrap();
        let (_repo, worktree) =
            super::get_temp_worktree_and_repo(&mut original, "non-verifiable").unwrap();
        let workspace = super::ReconstructedWorkspace::new(worktree, "HEAD".into(), None).unwrap();
        let package = workspace.package("non-verifiable").unwrap();
        let package_dir = package.manifest_path.parent().unwrap();

        assert_eq!(package.version.to_string(), "0.1.0");
        // Normalize line endings to allow Git's Windows checkout conversion.
        assert_eq!(
            fs_err::read_to_string(package_dir.join("src/lib.rs"))
                .unwrap()
                .replace("\r\n", "\n"),
            "pub fn example() {}\n"
        );
        let files = crate::get_cargo_package_files(package_dir).unwrap();
        assert!(!files.iter().any(|file| file == "excluded.txt"));
        // The build script never ran.
        assert!(!package_dir.join("generated.txt").exists());
    }

    #[test]
    fn reconstruction_preserves_existing_package_named_worktree() {
        // Create an initial commit so the worktrees have a branch target.
        let root = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(root.path().join("repo")).unwrap();
        let tree_id = repo.index().unwrap().write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("test", "test@example.com").unwrap();
        let initial_commit = repo
            .commit(Some("HEAD"), &signature, &signature, "initial", &tree, &[])
            .unwrap();

        // Simulate a user's worktree named after the package, with uncommitted work.
        let existing_path = root.path().join("mylib");
        let existing = repo.worktree("mylib", &existing_path, None).unwrap();
        let uncommitted_file = existing_path.join("notes.txt");
        fs_err::write(&uncommitted_file, "work in progress").unwrap();

        // Reconstruction must create a separate worktree despite the name collision.
        let mut original = super::GitRepo::open(repo.path()).unwrap();
        let (temporary_repo, temporary) =
            super::get_temp_worktree_and_repo(&mut original, "mylib").unwrap();
        let temporary_path = temporary.path().to_path_buf();
        assert_ne!(temporary_path, existing_path);
        assert!(existing.validate().is_ok());

        // Dropping the temporary worktree must clean up only its own resources.
        drop(temporary_repo);
        drop(temporary);

        assert!(!temporary_path.exists());
        assert_eq!(repo.worktrees().unwrap().len(), 1);

        // The user's worktree, uncommitted file, and branch target must remain intact.
        assert!(existing.validate().is_ok());
        assert_eq!(
            fs_err::read_to_string(&uncommitted_file).unwrap(),
            "work in progress"
        );
        assert_eq!(
            repo.find_branch("mylib", git2::BranchType::Local)
                .unwrap()
                .get()
                .target(),
            Some(initial_commit)
        );
    }

    #[tokio::test]
    async fn git_only_update_resolves_direct_and_transitive_sibling_path_deps() {
        let root = crate::fs_utils::Utf8TempDir::new().unwrap();
        let src = root.path().join("src");
        let app_repo = src.join("app-repo");
        let direct_dep = src.join("direct-sibling");
        let mid_ws = src.join("mid-workspace");
        let transitive_ws = src.join("transitive-workspace");

        // Direct sibling crate.
        write_package(&direct_dep, "direct-sibling", "0.1.0", "");
        fs_err::write(
            direct_dep.join("src/lib.rs"),
            "pub fn direct() -> u32 { 1 }\n",
        )
        .unwrap();

        // Transitive sibling workspace referenced by `mid-workspace`'s backend member.
        fs_err::create_dir_all(&transitive_ws).unwrap();
        fs_err::write(
            transitive_ws.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/leaf-*\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        write_package(
            &transitive_ws.join("crates/leaf-core"),
            "leaf-core",
            "0.1.0",
            "",
        );
        fs_err::write(
            transitive_ws.join("crates/leaf-core/src/lib.rs"),
            "pub fn leaf() -> u32 { 2 }\n",
        )
        .unwrap();

        // Intermediate sibling workspace whose `interface/api` is consumed by `app-repo`
        // and whose `backend/driver` path-depends on `../../../transitive-workspace/crates/leaf-core`.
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
            "[dependencies]\nleaf-core = { path = \"../../../transitive-workspace/crates/leaf-core\" }\n",
        );

        // Main git_only rolling workspace with three crates:
        // `independent`, `core-lib` (uses sibling deps), and `cli` (depends on `core-lib`).
        fs_err::create_dir_all(&app_repo).unwrap();
        let repo = git_cmd::Repo::init(&app_repo);
        fs_err::write(
            app_repo.join("Cargo.toml"),
            r#"[workspace]
members = ["independent", "core-lib", "cli"]
resolver = "3"

[workspace.dependencies]
direct-sibling = { path = "../direct-sibling", version = "0.1.0" }
mid-api = { path = "../mid-workspace/interface/api", version = "0.1.0" }
core-lib = { path = "core-lib", version = "=0.1.0" }
"#,
        )
        .unwrap();
        write_package(&app_repo.join("independent"), "independent", "0.1.0", "");
        write_package(
            &app_repo.join("core-lib"),
            "core-lib",
            "0.1.0",
            "[dependencies]\ndirect-sibling.workspace = true\nmid-api.workspace = true\n",
        );
        write_package(
            &app_repo.join("cli"),
            "cli",
            "0.1.0",
            "[dependencies]\ncore-lib.workspace = true\n",
        );
        crate::test_utils::generate_lockfile(&app_repo);

        repo.add_all_and_commit("feat: initial release").unwrap();
        for name in ["independent", "core-lib", "cli"] {
            repo.tag(&format!("{name}-v0.1.0"), "initial release")
                .unwrap();
        }

        let make_request = || {
            let metadata =
                cargo_utils::get_manifest_metadata(&app_repo.join("Cargo.toml")).unwrap();
            let config = crate::UpdateConfig {
                git_only: Some(true),
                semver_check: false,
                ..Default::default()
            }
            .with_rolling_version_group("app");
            super::UpdateRequest::new(metadata)
                .unwrap()
                .with_default_package_config(config)
        };

        // 1. Direct reconstruction produces zero false diffs and cleans up safely on drop.
        let req = make_request();
        let (reconstructed_pkgs, workspaces) = super::collect_git_only_packages(
            req.cargo_metadata().workspace_packages(),
            repo.directory(),
            repo.directory(),
            None,
            &req,
            true,
        )
        .unwrap();
        assert_eq!(workspaces.len(), 1);
        let worktree_temp_base = workspaces[0].worktree.temp_base().unwrap().to_path_buf();
        for name in ["independent", "core-lib", "cli"] {
            let released_dir = reconstructed_pkgs[name]
                .package
                .manifest_path
                .parent()
                .unwrap();
            assert!(
                crate::are_packages_equal(&app_repo.join(name), released_dir).unwrap(),
                "unchanged package `{name}` must compare equal with zero false diffs"
            );
        }
        drop(reconstructed_pkgs);
        drop(workspaces);
        assert!(
            !worktree_temp_base.exists(),
            "dropping reconstructed workspace must remove temp dir"
        );
        // Real sibling and transitive directories must remain completely intact.
        assert_eq!(
            fs_err::read_to_string(direct_dep.join("src/lib.rs")).unwrap(),
            "pub fn direct() -> u32 { 1 }\n"
        );
        assert!(mid_ws.join("backend/driver/Cargo.toml").is_file());
        assert_eq!(
            fs_err::read_to_string(transitive_ws.join("crates/leaf-core/src/lib.rs")).unwrap(),
            "pub fn leaf() -> u32 { 2 }\n"
        );

        // 2. No-op when unchanged: `next_versions` returns zero updates.
        let req = make_request();
        let (updates, temp_repo) = super::next_versions(&req).await.unwrap();
        assert!(
            updates.updates().is_empty(),
            "expected no-op update, got: {:?}",
            updates
                .updates()
                .iter()
                .map(|(p, u)| (&p.name, &u.version))
                .collect::<Vec<_>>()
        );
        let temp_repo_dir = temp_repo.repo.directory().to_path_buf();
        drop(temp_repo);
        assert!(!temp_repo_dir.exists());

        // 3. Selective rolling bump when `core-lib` changes: `core-lib` and dependent `cli`
        //    bump to 0.1.1 while `independent` remains at 0.1.0.
        fs_err::write(
            app_repo.join("core-lib/src/lib.rs"),
            "pub fn core() -> u32 { 42 }\n",
        )
        .unwrap();
        repo.add_all_and_commit("fix: update core-lib").unwrap();

        let req = make_request();
        let (updates, temp_repo) = crate::update(&req).await.unwrap();
        drop(temp_repo);

        let bumped_versions: BTreeMap<String, String> = updates
            .updates()
            .iter()
            .map(|(p, u)| (p.name.to_string(), u.version.to_string()))
            .collect();
        assert_eq!(
            bumped_versions,
            BTreeMap::from([
                ("cli".to_owned(), "0.1.1".to_owned()),
                ("core-lib".to_owned(), "0.1.1".to_owned()),
            ])
        );
        let refreshed = cargo_utils::get_manifest_metadata(&app_repo.join("Cargo.toml")).unwrap();
        let versions: BTreeMap<String, String> = refreshed
            .workspace_packages()
            .into_iter()
            .map(|p| (p.name.to_string(), p.version.to_string()))
            .collect();
        assert_eq!(
            versions,
            BTreeMap::from([
                ("cli".to_owned(), "0.1.1".to_owned()),
                ("core-lib".to_owned(), "0.1.1".to_owned()),
                ("independent".to_owned(), "0.1.0".to_owned()),
            ])
        );

        // Sibling directories remain untouched after the full update pipeline.
        assert_eq!(
            fs_err::read_to_string(direct_dep.join("src/lib.rs")).unwrap(),
            "pub fn direct() -> u32 { 1 }\n"
        );
        assert_eq!(
            fs_err::read_to_string(transitive_ws.join("crates/leaf-core/src/lib.rs")).unwrap(),
            "pub fn leaf() -> u32 { 2 }\n"
        );
    }

    #[tokio::test]
    async fn git_only_handles_removed_historical_sibling_and_multi_level_parent_deps() {
        let root = crate::fs_utils::Utf8TempDir::new().unwrap();
        let org_a = root.path().join("org-a");
        let org_b = root.path().join("org-b");
        let repo_dir = org_a.join("my-app");
        let historical_sibling = org_a.join("historical-sibling");
        let deep_dep = org_b.join("deep-dep");

        write_package(&historical_sibling, "historical-sibling", "0.1.0", "");
        write_package(&deep_dep, "deep-dep", "0.1.0", "");

        // Initial release depends on BOTH a `../` sibling and a `../../` multi-level external crate.
        fs_err::create_dir_all(&repo_dir).unwrap();
        let repo = git_cmd::Repo::init(&repo_dir);
        write_package(
            &repo_dir,
            "my-app",
            "0.1.0",
            "[dependencies]\nhistorical-sibling = { path = \"../historical-sibling\" }\ndeep-dep = { path = \"../../org-b/deep-dep\" }\n",
        );
        repo.add_all_and_commit("feat: initial release").unwrap();
        repo.tag("v0.1.0", "initial release").unwrap();

        // Intermediate commit touches source while still referencing `../historical-sibling`.
        fs_err::write(repo_dir.join("src/lib.rs"), "pub fn v1() -> u32 { 1 }\n").unwrap();
        repo.add_all_and_commit("fix: intermediate change while historical sibling present")
            .unwrap();

        // HEAD removes `../historical-sibling` while keeping `../../org-b/deep-dep`.
        fs_err::write(
            repo_dir.join("Cargo.toml"),
            package_manifest(
                "my-app",
                "0.1.0",
                "[dependencies]\ndeep-dep = { path = \"../../org-b/deep-dep\" }\n",
            ),
        )
        .unwrap();
        repo.add_all_and_commit("chore: drop historical sibling dependency")
            .unwrap();

        let metadata = cargo_utils::get_manifest_metadata(&repo_dir.join("Cargo.toml")).unwrap();
        let req = super::UpdateRequest::new(metadata)
            .unwrap()
            .with_default_package_config(crate::UpdateConfig {
                git_only: Some(true),
                semver_check: false,
                ..Default::default()
            });

        let (updates, temp_repo) = super::next_versions(&req).await.unwrap();
        assert_eq!(updates.updates().len(), 1);
        assert_eq!(updates.updates()[0].1.version.to_string(), "0.1.1");

        drop(temp_repo);
        // Real external directories remain untouched.
        assert!(historical_sibling.join("Cargo.toml").is_file());
        assert!(deep_dep.join("Cargo.toml").is_file());
    }
}
