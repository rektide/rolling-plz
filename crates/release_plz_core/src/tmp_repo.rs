use anyhow::Context as _;
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use git_cmd::Repo;

use crate::{
    copy_dir::{
        copy_missing_tracked_paths, resolve_git_file_dir, sync_jj_tags_into_git_dir,
        synthesize_isolated_git_dir,
    },
    copy_to_temp_dir,
    fs_utils::Utf8TempDir,
    jj::{JjTipState, JjWorkspace, discover_jj_workspace, ensure_repo_remote_exists},
    new_project_root,
};

#[derive(Debug)]
pub struct TempRepo {
    // temporary directory that will be deleted in the `Drop` method
    _temp_dir: Utf8TempDir,
    pub repo: Repo,
    /// Selected Git remote name (explicit `--git-remote` / `git_remote`, tracked jj bookmark
    /// remote, or Git's upstream remote / `origin`).
    pub remote: String,
    /// Present when this temporary repository was created from a Jujutsu workspace.
    pub jj: Option<TempJjMetadata>,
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
            _temp_dir: temp_dir,
            repo,
            remote,
            jj: None,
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
        let jj_ws = discover_jj_workspace(project_root)?;
        let tmp_parent = copy_to_temp_dir(project_root)?;
        let tmp_root = new_project_root(project_root, tmp_parent.path())?;
        Self::initialize_copied_repo(project_root, tmp_parent, &tmp_root, jj_ws, explicit_remote)
    }

    /// Copy `project_root` into an isolated temporary repository and also return the relocated
    /// manifest directory inside the temporary copy.
    pub fn from_project_and_manifest_dir(
        project_root: &Utf8Path,
        manifest_dir: &Utf8Path,
        explicit_remote: Option<&str>,
    ) -> anyhow::Result<(Self, Utf8PathBuf)> {
        let jj_ws = discover_jj_workspace(project_root)?;
        let tmp_parent = copy_to_temp_dir(project_root)?;
        let tmp_manifest_dir =
            crate::new_manifest_dir_path(project_root, manifest_dir, tmp_parent.path())?;
        let tmp_root = new_project_root(project_root, tmp_parent.path())?;
        let temp_repo = Self::initialize_copied_repo(
            project_root,
            tmp_parent,
            &tmp_root,
            jj_ws,
            explicit_remote,
        )?;
        Ok((temp_repo, tmp_manifest_dir))
    }

    fn initialize_copied_repo(
        project_root: &Utf8Path,
        tmp_parent: Utf8TempDir,
        tmp_root: &Utf8Path,
        jj_ws: Option<JjWorkspace>,
        explicit_remote: Option<&str>,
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
                _temp_dir: tmp_parent,
                repo,
                remote,
                jj: Some(TempJjMetadata { workspace: jj, tip }),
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
            _temp_dir: tmp_parent,
            repo,
            remote,
            jj: None,
        })
    }
}
