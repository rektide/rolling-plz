use anyhow::Context as _;
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use git_cmd::Repo;

use crate::{
    copy_dir::{
        copy_dir, copy_missing_tracked_paths, resolve_git_file_dir, sync_jj_tags_into_git_dir,
        synthesize_isolated_git_dir,
    },
    external_paths::{self, ExternalPathPlan},
    fs_utils::{self, Utf8TempDir},
    jj::{JjTipState, JjWorkspace, discover_jj_workspace, ensure_repo_remote_exists},
    new_project_root,
};

#[derive(Debug)]
pub struct TempRepo {
    // temporary directory that will be deleted in the `Drop` method
    temp_dir: Utf8TempDir,
    pub repo: Repo,
    /// Selected Git remote name (explicit `--git-remote` / `git_remote`, tracked jj bookmark
    /// remote, or Git's upstream remote / `origin`).
    pub remote: String,
    /// Present when this temporary repository was created from a Jujutsu workspace.
    pub jj: Option<TempJjMetadata>,
    /// Original repository root on disk used to resolve external relative path
    /// dependencies (including when checking out historical commits in `repo`).
    original_root: Option<Utf8PathBuf>,
    /// Relative directory of the Cargo workspace manifest inside the repository, if any.
    manifest_rel_dir: Option<Utf8PathBuf>,
}

#[derive(Debug, Clone)]
pub struct TempJjMetadata {
    pub workspace: JjWorkspace,
    pub tip: JjTipState,
}

impl TempRepo {
    pub fn new(temp_dir: Utf8TempDir, directory: impl AsRef<Utf8Path>) -> anyhow::Result<Self> {
        let repo = Repo::new(directory)?;
        let remote = repo.original_remote().to_string();
        Ok(Self {
            temp_dir,
            repo,
            remote,
            jj: None,
            original_root: None,
            manifest_rel_dir: None,
        })
    }

    /// Copy `project_root` into an isolated temporary repository ready for Git and `libgit2`
    /// operations.
    ///
    /// Supports plain Git repositories, linked Git worktrees (including relative `gitdir:` files),
    /// colocated Jujutsu workspaces, and non-colocated Jujutsu primary/secondary workspaces.
    pub fn from_project_root(
        project_root: &Utf8Path,
        explicit_remote: Option<&str>,
    ) -> anyhow::Result<Self> {
        let (temp_repo, _) = Self::from_project_and_manifest_dir_with_origin(
            project_root,
            project_root,
            explicit_remote,
            project_root,
        )?;
        Ok(temp_repo)
    }

    /// Copy `project_root` into an isolated temporary repository and also return the relocated
    /// manifest directory inside the temporary copy.
    pub fn from_project_and_manifest_dir(
        project_root: &Utf8Path,
        manifest_dir: &Utf8Path,
        explicit_remote: Option<&str>,
    ) -> anyhow::Result<(Self, Utf8PathBuf)> {
        Self::from_project_and_manifest_dir_with_origin(
            project_root,
            manifest_dir,
            explicit_remote,
            project_root,
        )
    }

    /// Like [`Self::from_project_and_manifest_dir`], resolving out-of-repo relative
    /// path dependencies against `original_root` (which may differ from `project_root`
    /// when `project_root` is already a temporary copy, as in `release-pr`).
    pub fn from_project_and_manifest_dir_with_origin(
        project_root: &Utf8Path,
        manifest_dir: &Utf8Path,
        explicit_remote: Option<&str>,
        original_root: &Utf8Path,
    ) -> anyhow::Result<(Self, Utf8PathBuf)> {
        let jj_ws = discover_jj_workspace(project_root)?;
        let external_origin = fs_utils::canonicalize_utf8(original_root)
            .unwrap_or_else(|_| original_root.to_path_buf());
        let manifest_rel_dir = external_paths::manifest_relative_dir(project_root, manifest_dir);
        let external_plan =
            ExternalPathPlan::discover(project_root, &external_origin, manifest_rel_dir.as_deref());
        let depth = external_plan.required_depth(&external_origin);

        let tmp_parent = Utf8TempDir::new().context("cannot create temporary directory")?;
        let copy_parent =
            external_paths::prepare_checkout_parent(tmp_parent.path(), &external_origin, depth)?;
        copy_dir(project_root, &copy_parent).with_context(|| {
            format!("cannot copy directory {project_root:?} to {copy_parent:?}")
        })?;

        let tmp_manifest_dir =
            crate::new_manifest_dir_path(project_root, manifest_dir, &copy_parent)?;
        let tmp_root = new_project_root(project_root, &copy_parent)?;
        external_plan.materialize(&tmp_root, tmp_parent.path());

        let temp_repo = Self::initialize_copied_repo(
            project_root,
            tmp_parent,
            &tmp_root,
            jj_ws,
            explicit_remote,
            external_origin,
            manifest_rel_dir,
        )?;
        Ok((temp_repo, tmp_manifest_dir))
    }

    /// Ensure any external relative path dependencies referenced by the currently
    /// checked-out commit in `self.repo` are symlinked inside this temporary directory.
    pub(crate) fn ensure_external_paths(&self) {
        if let Some(original_root) = &self.original_root {
            external_paths::ensure_links_in_checkout(
                self.repo.directory(),
                self.temp_dir.path(),
                original_root,
                self.manifest_rel_dir.as_deref(),
            );
        }
    }

    fn initialize_copied_repo(
        project_root: &Utf8Path,
        tmp_parent: Utf8TempDir,
        tmp_root: &Utf8Path,
        jj_ws: Option<JjWorkspace>,
        explicit_remote: Option<&str>,
        original_root: Utf8PathBuf,
        manifest_rel_dir: Option<Utf8PathBuf>,
    ) -> anyhow::Result<Self> {
        if let Some(jj) = jj_ws {
            let tip = jj.query_tip_state()?;
            let tags = jj.list_tags()?;
            let remote = jj.resolve_remote(&tip, explicit_remote, None)?;

            let needs_synthesis = !jj.is_colocated || project_root.join(".git").is_file();
            if needs_synthesis {
                let tracked = jj.tracked_files_at(&tip.head_commit)?;
                copy_missing_tracked_paths(project_root, tmp_root, &tracked)?;
                synthesize_isolated_git_dir(
                    tmp_root,
                    &jj.backing_git_dir,
                    None,
                    Some(&tip.head_commit),
                )
                .with_context(|| {
                    format!(
                        "failed to synthesize isolated Git repo for jj workspace `{project_root}`"
                    )
                })?;
            }
            sync_jj_tags_into_git_dir(&tmp_root.join(".git"), &tags)?;

            let repo = Repo::new(tmp_root)?;
            if explicit_remote.is_some() {
                ensure_repo_remote_exists(&repo, &remote)?;
            }
            return Ok(Self {
                temp_dir: tmp_parent,
                repo,
                remote,
                jj: Some(TempJjMetadata { workspace: jj, tip }),
                original_root: Some(original_root),
                manifest_rel_dir,
            });
        }

        // Plain Git linked worktree or `--separate-git-dir` (where `.git` is a file).
        if project_root.join(".git").is_file() {
            let wt_git_dir = resolve_git_file_dir(project_root)?;
            synthesize_isolated_git_dir(tmp_root, &wt_git_dir, Some(&wt_git_dir), None)
                .with_context(|| {
                    format!("failed to synthesize isolated Git repo for worktree `{project_root}`")
                })?;
        }

        let repo = Repo::new(tmp_root)?;
        let remote = if let Some(remote) = explicit_remote {
            ensure_repo_remote_exists(&repo, remote)?;
            remote.to_string()
        } else {
            repo.original_remote().to_string()
        };
        Ok(Self {
            temp_dir: tmp_parent,
            repo,
            remote,
            jj: None,
            original_root: Some(original_root),
            manifest_rel_dir,
        })
    }
}
