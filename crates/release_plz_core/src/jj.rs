use std::{collections::BTreeMap, process::Command};

use anyhow::{Context as _, anyhow, bail};
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use tracing::{debug, trace};

use crate::{RepoUrl, fs_utils};

/// The all-zero commit ID that Jujutsu uses for the virtual root commit.
const JJ_ROOT_COMMIT_ID: &str = "0000000000000000000000000000000000000000";

/// Discovered Jujutsu (`jj`) workspace backed by a Git object store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjWorkspace {
    /// Directory containing `.jj/`.
    pub workspace_root: Utf8PathBuf,
    /// Canonical path to the backing Git directory (e.g. `<parent>/.git` or `<jj_repo>/store/git`).
    pub backing_git_dir: Utf8PathBuf,
    /// Whether `workspace_root` also contains a legitimate colocated `.git` entry
    /// (directory or linked worktree file) sharing `backing_git_dir`.
    pub is_colocated: bool,
}

/// Snapshot of the current Jujutsu working-copy revision (`@`) and analyzed tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjTipState {
    /// Git commit SHA of the analyzed tip (`@-` for a floating empty `@`, else `@` or `@-`).
    pub head_commit: String,
    /// Whether `@` has no uncommitted working-copy changes.
    pub is_clean: bool,
    /// True when `@` is a single floating empty, undescribed commit atop `@-` (`jj new` state).
    pub is_floating_empty_wc: bool,
    /// Revset of the commit whose bookmarks should be inspected (`"@-"` or `"@"`).
    pub tip_revset: &'static str,
}

/// A local Jujutsu bookmark and the real Git remotes it tracks (excluding jj's internal `git` remote).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjBookmark {
    pub name: String,
    pub tracked_remotes: Vec<String>,
}

/// Discover whether `dir` resides inside a Jujutsu (`.jj`) workspace.
///
/// Walks upward from `dir` looking for `.jj` and `.git`:
/// - If `.jj` is encountered at `D` with no `.git` at `D`, returns `Ok(Some(JjWorkspace))`
///   with `is_colocated = false` (without falling through to an unrelated ancestor `.git`).
/// - If both `.jj` and `.git` exist at `D`, verifies that `D/.git` shares the same Git common dir
///   as `D/.jj`'s backing Git store; otherwise fails loudly so a stray/stub `.git` is never read.
/// - If `.git` is encountered before `.jj`, returns `Ok(None)` (plain Git repository).
pub fn discover_jj_workspace(dir: &Utf8Path) -> anyhow::Result<Option<JjWorkspace>> {
    let start = fs_utils::canonicalize_utf8(dir).unwrap_or_else(|_| dir.to_path_buf());
    for candidate in start.ancestors() {
        let jj_dir = candidate.join(".jj");
        let git_entry = candidate.join(".git");
        let has_jj = jj_dir.is_dir();
        let has_git = git_entry.try_exists()? || git_entry.is_symlink();

        if has_jj {
            let workspace_root = candidate.to_path_buf();
            let backing_git_dir = resolve_jj_backing_git_dir(&workspace_root)?;
            if has_git {
                validate_colocated_git(&workspace_root, &backing_git_dir)?;
            }
            debug!(
                "discovered jj workspace at {workspace_root} (colocated={has_git}, backing_git_dir={backing_git_dir})"
            );
            return Ok(Some(JjWorkspace {
                workspace_root,
                backing_git_dir,
                is_colocated: has_git,
            }));
        }

        if has_git {
            return Ok(None);
        }
    }
    Ok(None)
}

/// Resolve the canonical backing Git directory of a Jujutsu workspace.
fn resolve_jj_backing_git_dir(workspace_root: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
    match resolve_jj_backing_git_dir_from_fs(workspace_root) {
        Ok(path) => Ok(path),
        Err(fs_err) => {
            debug!("filesystem jj store resolution failed ({fs_err:#}); trying `jj git root`");
            match run_jj(workspace_root, &["--ignore-working-copy", "git", "root"]) {
                Ok(output) => {
                    let raw = Utf8PathBuf::from(output.trim());
                    let resolved = if raw.is_absolute() {
                        raw
                    } else {
                        workspace_root.join(raw)
                    };
                    fs_utils::canonicalize_utf8(&resolved).with_context(|| {
                        format!(
                            "backing Git directory `{resolved}` reported by `jj git root` does not exist"
                        )
                    })
                }
                Err(_) => Err(fs_err),
            }
        }
    }
}

fn resolve_jj_backing_git_dir_from_fs(workspace_root: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
    let jj_dir = workspace_root.join(".jj");
    let repo_entry = jj_dir.join("repo");
    let jj_repo_dir = if repo_entry.is_dir() {
        repo_entry
    } else if repo_entry.is_file() {
        let target = fs_err::read_to_string(&repo_entry)
            .with_context(|| format!("failed to read jj workspace pointer `{repo_entry}`"))?;
        let target = target.trim();
        anyhow::ensure!(
            !target.is_empty(),
            "jj workspace pointer `{repo_entry}` is empty"
        );
        let target_path = Utf8Path::new(target);
        if target_path.is_absolute() {
            target_path.to_path_buf()
        } else {
            jj_dir.join(target_path)
        }
    } else {
        bail!("jj workspace at `{workspace_root}` has no `.jj/repo` directory or pointer file");
    };

    let store_dir = jj_repo_dir.join("store");
    let store_type_path = store_dir.join("type");
    if store_type_path.is_file() {
        let store_type = fs_err::read_to_string(&store_type_path)
            .with_context(|| format!("failed to read `{store_type_path}`"))?;
        let store_type = store_type.trim();
        anyhow::ensure!(
            store_type == "git",
            "jj workspace at `{workspace_root}` uses unsupported store backend `{store_type}`; only Git-backed jj repositories are supported"
        );
    }

    let git_target_path = store_dir.join("git_target");
    let backing_git = if git_target_path.is_file() {
        let target = fs_err::read_to_string(&git_target_path)
            .with_context(|| format!("failed to read `{git_target_path}`"))?;
        let target = target.trim();
        anyhow::ensure!(!target.is_empty(), "`{git_target_path}` is empty");
        let target_path = Utf8Path::new(target);
        if target_path.is_absolute() {
            target_path.to_path_buf()
        } else {
            store_dir.join(target_path)
        }
    } else {
        store_dir.join("git")
    };

    fs_utils::canonicalize_utf8(&backing_git).with_context(|| {
        format!(
            "cannot resolve backing Git store `{backing_git}` for jj workspace `{workspace_root}`"
        )
    })
}

/// Verify that a `.git` entry alongside `.jj` actually belongs to `backing_git_dir`.
///
/// Handles both primary colocated repos (`.git/` directory == `backing_git_dir`) and
/// worktree-colocated secondary workspaces (`.git` file whose `--git-common-dir` == `backing_git_dir`).
fn validate_colocated_git(
    workspace_root: &Utf8Path,
    backing_git_dir: &Utf8Path,
) -> anyhow::Result<()> {
    let git_entry = workspace_root.join(".git");
    let common_dir = git_cmd::git_in_dir(workspace_root, &["rev-parse", "--git-common-dir"])
        .with_context(|| {
            format!(
                "found both `.jj` and `.git` at `{workspace_root}`, but `{git_entry}` is not a valid Git repository. \
                 Remove the stray `{git_entry}` or colocate the workspace properly."
            )
        })?;
    let common_dir_path = Utf8Path::new(common_dir.trim());
    let resolved_common = if common_dir_path.is_absolute() {
        common_dir_path.to_path_buf()
    } else {
        workspace_root.join(common_dir_path)
    };
    let canonical_common = fs_utils::canonicalize_utf8(&resolved_common).with_context(|| {
        format!("cannot resolve Git common directory `{resolved_common}` for `{git_entry}`")
    })?;

    anyhow::ensure!(
        canonical_common == backing_git_dir,
        "found an unrelated `.git` at `{git_entry}` (common dir `{canonical_common}`) alongside a jj workspace at `{workspace_root}` whose backing Git store is `{backing_git_dir}`. \
         Refusing to inspect the mismatched `.git` repository; remove the stray `.git` entry or colocate the jj workspace."
    );
    Ok(())
}

impl JjWorkspace {
    /// Snapshot the working copy (standard jj behavior) and return the analyzed tip commit
    /// and cleanliness status.
    pub fn query_tip_state(&self) -> anyhow::Result<JjTipState> {
        let template = concat!(
            "commit_id ++ \"\\n\" ++ ",
            "empty ++ \"\\n\" ++ ",
            "conflict ++ \"\\n\" ++ ",
            "if(description == \"\", \"empty_desc\", \"has_desc\") ++ \"\\n\" ++ ",
            "parents.map(|p| p.commit_id()).join(\" \") ++ \"\\n\"",
        );
        let output = run_jj(
            &self.workspace_root,
            &["log", "--no-graph", "-r", "@", "-T", template],
        )?;
        parse_tip_state(&output)
    }

    /// List all local tags known to jj (including unexported `jj tag set` tags) as `(name, commit_id)`.
    pub fn list_tags(&self) -> anyhow::Result<Vec<(String, String)>> {
        let template =
            "if(normal_target, name ++ \"\\t\" ++ normal_target.commit_id() ++ \"\\n\", \"\")";
        let output = run_jj(
            &self.workspace_root,
            &["--ignore-working-copy", "tag", "list", "-T", template],
        )?;
        let mut tags = Vec::new();
        for line in output.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some((name, commit_id)) = line.split_once('\t')
                && !name.is_empty()
                && !commit_id.is_empty()
            {
                tags.push((name.to_string(), commit_id.to_string()));
            }
        }
        Ok(tags)
    }

    /// List local bookmarks pointing at `revset`, along with any real Git remotes they track.
    pub fn bookmarks_at(&self, revset: &str) -> anyhow::Result<Vec<JjBookmark>> {
        let template = "name ++ \"\\t\" ++ coalesce(remote, \"\") ++ \"\\t\" ++ tracked ++ \"\\n\"";
        let output = run_jj(
            &self.workspace_root,
            &[
                "--ignore-working-copy",
                "bookmark",
                "list",
                "-a",
                "-r",
                revset,
                "-T",
                template,
            ],
        )?;
        Ok(parse_bookmarks(&output))
    }

    /// Resolve which Git remote to use for this jj workspace.
    ///
    /// Precedence:
    /// 1. Explicit `explicit_remote` (`--git-remote` / `[workspace] git_remote`)
    /// 2. Unique tracked remote of `base_branch` (if provided) on `tip.tip_revset`
    /// 3. Unique tracked remote across local bookmarks on `tip.tip_revset`
    /// 4. Fallback `"origin"`
    pub fn resolve_remote(
        &self,
        tip: &JjTipState,
        explicit_remote: Option<&str>,
        base_branch: Option<&str>,
    ) -> anyhow::Result<String> {
        if let Some(remote) = explicit_remote {
            self.ensure_remote_exists(remote)?;
            return Ok(remote.to_string());
        }

        let bookmarks = self.bookmarks_at(tip.tip_revset)?;
        if let Some(branch) = base_branch
            && let Some(bm) = bookmarks.iter().find(|b| b.name == branch)
            && bm.tracked_remotes.len() == 1
        {
            return Ok(bm.tracked_remotes[0].clone());
        }

        let mut unique_remotes: Vec<&str> = bookmarks
            .iter()
            .flat_map(|b| b.tracked_remotes.iter().map(String::as_str))
            .collect();
        unique_remotes.sort_unstable();
        unique_remotes.dedup();
        if unique_remotes.len() == 1 {
            return Ok(unique_remotes[0].to_string());
        }

        Ok("origin".to_string())
    }

    /// Resolve the PR base branch for `release-pr` in a jj workspace.
    ///
    /// Precedence:
    /// 1. Explicit `explicit_base_branch` (`--base-branch` / `[workspace] pr_base_branch`)
    /// 2. Unique local bookmark at `tip.tip_revset` (`@-` when standing on a floating empty `@`)
    /// 3. If multiple local bookmarks exist there, narrow by tracking `explicit_remote` (if given)
    ///    or by having any tracked remote (e.g. `main` alongside an untracked milestone bookmark).
    pub fn resolve_base_branch(
        &self,
        tip: &JjTipState,
        explicit_base_branch: Option<&str>,
        explicit_remote: Option<&str>,
    ) -> anyhow::Result<String> {
        if let Some(branch) = explicit_base_branch {
            return Ok(branch.to_string());
        }

        let bookmarks = self.bookmarks_at(tip.tip_revset)?;
        if bookmarks.is_empty() {
            bail!(
                "cannot determine base branch for release-pr: no jj bookmark points at `{}` ({}). \
                 Set a bookmark there (e.g. `jj bookmark set main -r {}`) or pass `--base-branch` / `pr_base_branch`.",
                tip.tip_revset,
                &tip.head_commit[..tip.head_commit.len().min(12)],
                tip.tip_revset,
            );
        }

        if bookmarks.len() == 1 {
            return Ok(bookmarks[0].name.clone());
        }

        if let Some(remote) = explicit_remote {
            let matching: Vec<&JjBookmark> = bookmarks
                .iter()
                .filter(|b| b.tracked_remotes.iter().any(|r| r == remote))
                .collect();
            if matching.len() == 1 {
                return Ok(matching[0].name.clone());
            }
        }

        let tracked: Vec<&JjBookmark> = bookmarks
            .iter()
            .filter(|b| !b.tracked_remotes.is_empty())
            .collect();
        if tracked.len() == 1 {
            return Ok(tracked[0].name.clone());
        }

        let names: Vec<&str> = bookmarks.iter().map(|b| b.name.as_str()).collect();
        bail!(
            "multiple jj bookmarks point at `{}` ({names:?}); specify which one to target with `--base-branch` or `pr_base_branch`.",
            tip.tip_revset
        );
    }

    /// Read `remote.<remote>.url` from the backing Git store.
    pub fn remote_url(&self, remote: &str) -> anyhow::Result<String> {
        let param = format!("remote.{remote}.url");
        let output = run_git_on_backing_dir(&self.backing_git_dir, &["config", "--get", &param])
            .with_context(|| {
                format!(
                    "git remote `{remote}` not found in jj backing Git store `{}`",
                    self.backing_git_dir
                )
            })?;
        Ok(output.trim().to_string())
    }

    /// Verify that `remote` is configured in the backing Git store.
    pub fn ensure_remote_exists(&self, remote: &str) -> anyhow::Result<()> {
        drop(self.remote_url(remote)?);
        Ok(())
    }

    /// Check whether `file` is committed in `head_commit` inside the backing Git store.
    pub fn is_file_committed(&self, head_commit: &str, file: &Utf8Path) -> anyhow::Result<bool> {
        let canonical_file =
            fs_utils::canonicalize_utf8(file).unwrap_or_else(|_| file.to_path_buf());
        let relative = canonical_file
            .strip_prefix(&self.workspace_root)
            .unwrap_or(file);
        let rel_str = relative.as_str().replace('\\', "/");
        let output = run_git_on_backing_dir(
            &self.backing_git_dir,
            &["ls-tree", "--name-only", head_commit, "--", &rel_str],
        )?;
        Ok(!output.trim().is_empty())
    }

    /// Check whether `file` is ignored by Git ignore rules in this workspace.
    #[must_use]
    pub fn is_file_ignored(&self, file: &Utf8Path) -> bool {
        let canonical_file =
            fs_utils::canonicalize_utf8(file).unwrap_or_else(|_| file.to_path_buf());
        let relative = canonical_file
            .strip_prefix(&self.workspace_root)
            .unwrap_or(file);
        Command::new("git")
            .arg("-c")
            .arg("core.bare=false")
            .arg("--git-dir")
            .arg(&self.backing_git_dir)
            .arg("--work-tree")
            .arg(&self.workspace_root)
            .args(["check-ignore", "--no-index", "--", relative.as_str()])
            .current_dir(&self.workspace_root)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// List tracked paths in `head_commit` from the backing Git store.
    pub fn tracked_files_at(&self, head_commit: &str) -> anyhow::Result<Vec<Utf8PathBuf>> {
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(&self.backing_git_dir)
            .args(["ls-tree", "-r", "-z", "--name-only", head_commit])
            .output()
            .with_context(|| {
                format!(
                    "failed to list tracked files at {head_commit} in `{}`",
                    self.backing_git_dir
                )
            })?;
        anyhow::ensure!(
            output.status.success(),
            "failed to list tracked files at {head_commit} in `{}`: {}",
            self.backing_git_dir,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let stdout =
            std::str::from_utf8(&output.stdout).context("non-UTF-8 path in git ls-tree output")?;
        Ok(stdout
            .split_terminator('\0')
            .filter(|s| !s.is_empty())
            .map(Utf8PathBuf::from)
            .collect())
    }
}

/// Read `remote.<remote>.url` from a `git_cmd::Repo`.
pub(crate) fn repo_remote_url(repo: &git_cmd::Repo, remote: &str) -> anyhow::Result<String> {
    let param = format!("remote.{remote}.url");
    repo.git(&["config", "--get", &param]).with_context(|| {
        format!(
            "git remote `{remote}` not found in repository `{}`",
            repo.directory()
        )
    })
}

/// Verify that `remote` exists in `repo`'s Git configuration.
pub(crate) fn ensure_repo_remote_exists(repo: &git_cmd::Repo, remote: &str) -> anyhow::Result<()> {
    drop(repo_remote_url(repo, remote)?);
    Ok(())
}

/// Resolve the repository's remote URL from either a jj workspace or a plain Git repository,
/// honoring an optional explicit remote name.
pub fn repo_url_from_dir(dir: &Utf8Path, explicit_remote: Option<&str>) -> anyhow::Result<RepoUrl> {
    if let Some(jj) = discover_jj_workspace(dir)? {
        let tip = jj.query_tip_state()?;
        let remote = jj.resolve_remote(&tip, explicit_remote, None)?;
        let url = jj.remote_url(&remote)?;
        return RepoUrl::new(&url);
    }

    let repo = git_cmd::Repo::new(dir)?;
    if let Some(remote) = explicit_remote {
        let url = repo_remote_url(&repo, remote)?;
        return RepoUrl::new(&url);
    }
    RepoUrl::from_repo(&repo)
}

/// Check whether `Cargo.lock` next to `local_manifest` is both gitignored and committed.
/// Works for both plain Git repositories and non-colocated jj workspaces.
pub fn is_cargo_lock_ignored_and_committed(local_manifest: &Utf8Path) -> anyhow::Result<bool> {
    let manifest_dir = crate::manifest_dir(local_manifest)?;
    let cargo_lock_path = local_manifest.with_file_name("Cargo.lock");
    if let Some(jj) = discover_jj_workspace(manifest_dir)? {
        let tip = jj.query_tip_state()?;
        let ignored = jj.is_file_ignored(&cargo_lock_path);
        let committed = jj.is_file_committed(&tip.head_commit, &cargo_lock_path)?;
        return Ok(ignored && committed);
    }

    let repo_path = crate::root_repo_path(local_manifest)?;
    let is_cargo_lock_ignored = git_cmd::is_file_ignored(&repo_path, &cargo_lock_path);
    let is_cargo_lock_committed = git_cmd::is_file_committed(&repo_path, &cargo_lock_path);
    Ok(is_cargo_lock_ignored && is_cargo_lock_committed)
}

fn parse_tip_state(output: &str) -> anyhow::Result<JjTipState> {
    let mut lines = output.lines().map(|l| l.trim_end_matches('\r'));
    let commit_id = lines
        .next()
        .context("unexpected empty output from `jj log`")?
        .trim()
        .to_string();
    let empty = lines
        .next()
        .context("missing `empty` line in `jj log` output")?
        .trim()
        == "true";
    let conflict = lines
        .next()
        .context("missing `conflict` line in `jj log` output")?
        .trim()
        == "true";
    let has_empty_desc = lines
        .next()
        .context("missing description marker in `jj log` output")?
        .trim()
        == "empty_desc";
    let parents: Vec<String> = lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .map(ToString::to_string)
        .collect();

    anyhow::ensure!(
        !conflict,
        "the jj working copy (`@`) has unresolved conflicts; resolve them before running release-plz"
    );

    let only_root_parent = parents.len() == 1 && parents[0] == JJ_ROOT_COMMIT_ID;
    if empty && only_root_parent {
        bail!("jj repository does not contain any commit.");
    }

    if empty {
        if parents.len() == 1 && has_empty_desc {
            Ok(JjTipState {
                head_commit: parents[0].clone(),
                is_clean: true,
                is_floating_empty_wc: true,
                tip_revset: "@-",
            })
        } else {
            Ok(JjTipState {
                head_commit: commit_id,
                is_clean: true,
                is_floating_empty_wc: false,
                tip_revset: "@",
            })
        }
    } else {
        let (head_commit, tip_revset) = if parents.len() == 1 && !only_root_parent {
            (parents[0].clone(), "@-")
        } else {
            (commit_id, "@")
        };
        Ok(JjTipState {
            head_commit,
            is_clean: false,
            is_floating_empty_wc: false,
            tip_revset,
        })
    }
}

fn parse_bookmarks(output: &str) -> Vec<JjBookmark> {
    // Preserve bookmark discovery order via BTreeMap for deterministic errors.
    let mut local_bookmarks: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut tracked_by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for line in output.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\t');
        let Some(name) = parts.next() else {
            continue;
        };
        let remote = parts.next().unwrap_or_default();
        let tracked = parts.next().unwrap_or_default() == "true";

        if remote.is_empty() {
            local_bookmarks.entry(name.to_string()).or_default();
        } else if tracked && remote != "git" {
            tracked_by_name
                .entry(name.to_string())
                .or_default()
                .push(remote.to_string());
        }
    }

    for (name, remotes) in tracked_by_name {
        if let Some(entry) = local_bookmarks.get_mut(&name) {
            entry.extend(remotes);
        }
    }

    local_bookmarks
        .into_iter()
        .map(|(name, tracked_remotes)| JjBookmark {
            name,
            tracked_remotes,
        })
        .collect()
}

fn run_jj(workspace_root: &Utf8Path, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("jj")
        .arg("--no-pager")
        .arg("--color=never")
        .arg("-R")
        .arg(workspace_root)
        .args(args)
        .output()
        .with_context(|| {
            format!(
                "detected a Jujutsu (.jj) workspace at `{workspace_root}`, but failed to execute `jj {args:?}` (is `jj` installed on PATH?)"
            )
        })?;
    trace!("jj {:?}: status={}", args, output.status);
    if output.status.success() {
        String::from_utf8(output.stdout).context("non-UTF-8 stdout from `jj`")
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(anyhow!(
            "`jj {}` failed in `{workspace_root}`: {}{}",
            args.join(" "),
            stderr.trim(),
            if !stderr.trim().is_empty() && !stdout.trim().is_empty() {
                format!("\n{}", stdout.trim())
            } else {
                stdout.trim().to_string()
            }
        ))
    }
}

fn run_git_on_backing_dir(backing_git_dir: &Utf8Path, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(backing_git_dir)
        .args(args)
        .output()
        .with_context(|| format!("failed to execute `git --git-dir {backing_git_dir} {args:?}`"))?;
    if output.status.success() {
        String::from_utf8(output.stdout).context("non-UTF-8 stdout from `git`")
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(anyhow!(
            "git {:?} failed in backing git dir `{backing_git_dir}`: {}",
            args,
            stderr.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_floating_empty_wc_atop_parent() {
        let raw = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ntrue\nfalse\nempty_desc\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n";
        let state = parse_tip_state(raw).unwrap();
        assert_eq!(
            state,
            JjTipState {
                head_commit: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                is_clean: true,
                is_floating_empty_wc: true,
                tip_revset: "@-",
            }
        );
    }

    #[test]
    fn parses_empty_described_merge_commit() {
        let raw = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ntrue\nfalse\nhas_desc\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb cccccccccccccccccccccccccccccccccccccccc\n";
        let state = parse_tip_state(raw).unwrap();
        assert_eq!(
            state,
            JjTipState {
                head_commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                is_clean: true,
                is_floating_empty_wc: false,
                tip_revset: "@",
            }
        );
    }

    #[test]
    fn parses_dirty_working_copy() {
        let raw = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nfalse\nfalse\nempty_desc\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n";
        let state = parse_tip_state(raw).unwrap();
        assert_eq!(
            state,
            JjTipState {
                head_commit: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                is_clean: false,
                is_floating_empty_wc: false,
                tip_revset: "@-",
            }
        );
    }

    #[test]
    fn rejects_conflicted_working_copy() {
        let raw = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nfalse\ntrue\nempty_desc\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n";
        let err = parse_tip_state(raw).unwrap_err();
        assert!(err.to_string().contains("unresolved conflicts"), "{err:#}");
    }

    #[test]
    fn rejects_empty_repo_at_root() {
        let raw = format!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ntrue\nfalse\nempty_desc\n{JJ_ROOT_COMMIT_ID}\n"
        );
        let err = parse_tip_state(&raw).unwrap_err();
        assert!(
            err.to_string().contains("does not contain any commit"),
            "{err:#}"
        );
    }

    #[test]
    fn parses_bookmarks_ignoring_internal_git_remote() {
        let raw = concat!(
            "main\t\tfalse\n",
            "main\tgit\ttrue\n",
            "main\trektide\ttrue\n",
            "main\torigin\tfalse\n",
            "rolling-plz-publish-20261212\t\tfalse\n",
            "rolling-plz-publish-20261212\tgit\ttrue\n",
        );
        let bookmarks = parse_bookmarks(raw);
        assert_eq!(
            bookmarks,
            vec![
                JjBookmark {
                    name: "main".to_string(),
                    tracked_remotes: vec!["rektide".to_string()],
                },
                JjBookmark {
                    name: "rolling-plz-publish-20261212".to_string(),
                    tracked_remotes: vec![],
                },
            ]
        );
    }
}
