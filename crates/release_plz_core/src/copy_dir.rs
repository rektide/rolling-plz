use std::{io, path::Path, process::Command, sync::OnceLock};

use anyhow::Context;
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use tracing::{debug, trace};

use crate::fs_utils::strip_prefix;

pub(crate) fn create_symlink<P: AsRef<Path>, Q: AsRef<Path>>(
    original: P,
    link: Q,
) -> io::Result<()> {
    debug!(
        "creating symlink {:?} -> {:?}",
        &original.as_ref(),
        &link.as_ref()
    );

    #[cfg(unix)]
    return std::os::unix::fs::symlink(original, link);

    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(original, link);
}

/// Copy directory preserving symlinks.
/// Git objects are hard linked when possible.
/// `to` is created if it doesn't exist.
pub fn copy_dir(from: impl AsRef<Utf8Path>, to: impl AsRef<Utf8Path>) -> anyhow::Result<()> {
    let from = from.as_ref();
    anyhow::ensure!(from.is_dir(), "not a directory: {from:?}");
    let dir_name = from
        .components()
        .next_back()
        .with_context(|| format!("invalid path {from:?}"))?;
    let to = to.as_ref().join(dir_name);
    debug!("copying directory from {:?} to {:?}", from, to);
    if !to.exists() {
        trace!("creating directory {:?}", to);
        fs_err::create_dir_all(&to)?;
    }

    copy_directory(from, &to, from, &to)?;

    Ok(())
}

/// `to` must exist.
/// Keep the original copy roots when recursing so absolute symlinks can point
/// outside a submodule while remaining inside the copied project.
#[tracing::instrument]
fn copy_directory(
    from: &Utf8Path,
    to: &Utf8Path,
    root_from: &Utf8Path,
    root_to: &Utf8Path,
) -> Result<(), anyhow::Error> {
    let walker = ignore::WalkBuilder::new(from)
        // Read hidden files
        .hidden(false)
        // Don't consider `.ignore` files.
        .ignore(false)
        // Ignore the global `.gitignore` as it might cause issues.
        // For example, if it contains `.git/`, we will fail in recognizing the git directory later.
        .git_global(false)
        // Skip the root `.git` and `.jj` entries (depth 1) and their descendants;
        // `.git` is handled by the separate walker below without ignore filtering,
        // and `.jj` is VCS metadata that should never enter temporary Git copies.
        .filter_entry(|entry| {
            entry.depth() != 1 || (entry.file_name() != ".git" && entry.file_name() != ".jj")
        })
        .build_parallel();
    let git_path = from.join(".git");
    let objects_path = git_path.join("objects");
    let copy_walked_entry = |entry: Result<ignore::DirEntry, ignore::Error>| {
        let entry = entry.context("invalid entry")?;
        let destination =
            destination_path(to, &entry, from).context("failed to determine destination path")?;
        let file_type = entry.file_type().context("unknown file type")?;
        let source: &Utf8Path = entry.path().try_into()?;
        let file_copy = if source.starts_with(&objects_path) {
            FileCopy::HardLinkOrCopy
        } else {
            FileCopy::Copy
        };
        copy_entry(
            root_from,
            root_to,
            source,
            &destination,
            file_type,
            file_copy,
        )
    };
    copy_walked_entries(walker, copy_walked_entry)?;
    // Copy Git metadata without applying ignore rules: patterns such as `tags`
    // must not exclude `.git/refs/tags`. `.git` can also be a worktree's gitdir file.
    if git_path.try_exists()? || git_path.is_symlink() {
        let git_walker = ignore::WalkBuilder::new(&git_path)
            .standard_filters(false)
            .build_parallel();
        copy_walked_entries(git_walker, copy_walked_entry)?;
    }
    copy_tracked_files(from, to, root_from, root_to)?;
    Ok(())
}

/// Copying is dominated by file system calls, which take long for repositories
/// with many files, so copy from multiple threads.
/// The walker visits directories before their entries, so the destination
/// directory of an entry always exists.
fn copy_walked_entries(
    walker: ignore::WalkParallel,
    copy: impl Fn(Result<ignore::DirEntry, ignore::Error>) -> anyhow::Result<()> + Sync,
) -> anyhow::Result<()> {
    // Other threads can fail before they quit, so only the first error is kept.
    let first_error = OnceLock::new();
    walker.run(|| {
        Box::new(|entry| match copy(entry) {
            Ok(()) => ignore::WalkState::Continue,
            Err(error) => {
                first_error.get_or_init(|| error);
                ignore::WalkState::Quit
            }
        })
    });
    first_error.into_inner().map_or(Ok(()), Err)
}

/// Ignore rules only apply to untracked files. The walker can skip whole ignored
/// directories, so copy any missing tracked paths directly from the index.
fn copy_tracked_files(
    from: &Utf8Path,
    to: &Utf8Path,
    root_from: &Utf8Path,
    root_to: &Utf8Path,
) -> anyhow::Result<()> {
    // Only repository roots have their own index; plain directories and
    // uninitialized submodules must not discover a parent repository instead.
    let git_entry = from.join(".git");
    if !git_entry.try_exists()? {
        return Ok(());
    }
    let resolved_git_dir = if git_entry.is_file() {
        resolve_git_file_dir(from)?
    } else {
        git_entry
    };
    // Git supports index extensions such as split and sparse indexes that
    // libgit2 cannot read.
    let output = Command::new("git")
        .current_dir(from)
        .arg("--git-dir")
        .arg(&resolved_git_dir)
        .args(["ls-files", "--stage", "-z"])
        .output()
        .context("cannot list tracked files while copying directory")?;
    anyhow::ensure!(
        output.status.success(),
        "cannot list tracked files in {from}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tracked_files = std::str::from_utf8(&output.stdout).context("non-UTF-8 tracked path")?;
    for entry in tracked_files.split_terminator('\0') {
        let (index_metadata, relative) = entry
            .split_once('\t')
            .context("tracked entry has no path separator")?;
        let relative = Utf8Path::new(relative);
        let destination = to.join(relative);
        // Most tracked files were already copied by the walker. Gitlinks still
        // need their own index checked for ignored tracked files in submodules.
        if !index_metadata.starts_with("160000 ") && fs_err::symlink_metadata(&destination).is_ok()
        {
            continue;
        }
        // An ancestor replaced by a symlink makes this indexed path deleted.
        // symlink_metadata only avoids following symlinks at the final component.
        if relative
            .ancestors()
            .skip(1)
            .any(|ancestor| !ancestor.as_str().is_empty() && from.join(ancestor).is_symlink())
        {
            continue;
        }
        let source = from.join(relative);
        let metadata = match fs_err::symlink_metadata(&source) {
            Ok(metadata) => metadata,
            // Preserve working-tree deletions rather than restoring index contents.
            // An ancestor replaced by a file also makes the tracked path absent.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if metadata.is_dir() {
            // A tracked file replaced by a directory is deleted; its ignored,
            // untracked contents must not be copied by this fallback.
            if !index_metadata.starts_with("160000 ") {
                continue;
            }
            // Gitlinks represent submodules, whose tracked files have their own index.
            if destination.try_exists()? {
                copy_tracked_files(&source, &destination, root_from, root_to)?;
            } else {
                fs_err::create_dir_all(&destination)?;
                copy_directory(&source, &destination, root_from, root_to)?;
            }
        } else {
            match fs_err::symlink_metadata(&destination) {
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            fs_err::create_dir_all(destination.parent().context("tracked path has no parent")?)?;
            copy_entry(
                root_from,
                root_to,
                &source,
                &destination,
                metadata.file_type(),
                FileCopy::Copy,
            )?;
        }
    }
    Ok(())
}

/// How [`copy_entry`] copies regular files.
#[derive(Clone, Copy, Debug)]
enum FileCopy {
    Copy,
    /// Git never rewrites the files of its object database: it writes new
    /// objects, packs and indexes to temporary files that it renames, and
    /// deletes the files it no longer needs. So, like `git clone --local`, the
    /// copy can share them with the original repository instead of copying the
    /// whole history.
    /// When Git writes an object that already exists, it only refreshes the
    /// modification time of the existing file. That's shared with the original
    /// repository too, but at most delays its pruning of unreachable objects.
    HardLinkOrCopy,
}

#[expect(clippy::filetype_is_file)] // we want to distinguish between files and symlinks
fn copy_entry(
    root_from: &Utf8Path,
    root_to: &Utf8Path,
    source: &Utf8Path,
    destination: &Utf8Path,
    file_type: std::fs::FileType,
    file_copy: FileCopy,
) -> anyhow::Result<()> {
    if file_type.is_dir() {
        if destination != root_to {
            trace!("creating directory {:?}", destination);
            fs_err::create_dir_all(destination)?;
        }
    } else if file_type.is_symlink() {
        let original_link = Utf8Path::read_link_utf8(source)
            .with_context(|| format!("cannot read link {source:?}"))?;
        debug!("found symlink {:?} -> {:?}", source, original_link);
        let original_link = if original_link.is_relative() {
            original_link
        } else {
            let new_relative = strip_prefix(&original_link, root_from)?;
            root_to.join(new_relative)
        };
        create_symlink(&original_link, destination).with_context(|| {
            format!("cannot create symlink {original_link:?} -> {destination:?}")
        })?;
    } else if file_type.is_file() {
        trace!("copying file {:?} to {:?}", source, destination);
        let copied = match file_copy {
            FileCopy::Copy => fs_err::copy(source, destination).map(|_| ()),
            FileCopy::HardLinkOrCopy => hard_link_or_copy(source, destination),
        };
        match copied {
            Ok(()) => {}
            // Files such as Git's maintenance lock can disappear between the
            // directory walk and the copy. Preserve that concurrent deletion.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                trace!("skipping file that disappeared while copying: {:?}", source);
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot copy file {source:?} to {destination:?}"));
            }
        }
    }
    Ok(())
}

fn hard_link_or_copy(source: &Utf8Path, destination: &Utf8Path) -> io::Result<()> {
    fs_err::hard_link(source, destination).or_else(|error| {
        // The destination can be a hard link of the source: copying would
        // truncate the shared file, emptying the original.
        if error.kind() == io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        // E.g. the temporary directory is on another file system.
        trace!("cannot hard link {source:?}, copying it instead: {error}");
        fs_err::copy(source, destination).map(|_| ())
    })
}

fn destination_path(
    to: &Utf8Path,
    entry: &ignore::DirEntry,
    from: &Utf8Path,
) -> anyhow::Result<Utf8PathBuf> {
    let mut dest_path = to.to_path_buf();
    let relative = strip_prefix(entry.path().try_into()?, from)?;
    dest_path.push(relative);
    Ok(dest_path)
}

/// Resolve the target Git directory referenced by a `.git` file (`gitdir: <path>`).
pub(crate) fn resolve_git_file_dir(repo_dir: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
    let git_file = repo_dir.join(".git");
    let content = fs_err::read_to_string(&git_file)
        .with_context(|| format!("failed to read `{git_file}`"))?;
    let raw_target = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .with_context(|| format!("`{git_file}` does not contain a `gitdir:` entry"))?;
    let target = Utf8Path::new(raw_target);
    let resolved = if target.is_absolute() {
        target.to_path_buf()
    } else {
        repo_dir.join(target)
    };
    crate::fs_utils::canonicalize_utf8(&resolved)
        .with_context(|| format!("cannot resolve gitdir `{resolved}` from `{git_file}`"))
}

/// Resolve the Git common directory for a worktree `gitdir` (following `commondir` if present).
pub(crate) fn resolve_git_common_dir(git_dir: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
    let commondir_file = git_dir.join("commondir");
    if commondir_file.is_file() {
        let raw = fs_err::read_to_string(&commondir_file)
            .with_context(|| format!("failed to read `{commondir_file}`"))?;
        let raw = raw.trim();
        let target = Utf8Path::new(raw);
        let resolved = if target.is_absolute() {
            target.to_path_buf()
        } else {
            git_dir.join(target)
        };
        crate::fs_utils::canonicalize_utf8(&resolved).with_context(|| {
            format!("cannot resolve commondir `{resolved}` from `{commondir_file}`")
        })
    } else {
        crate::fs_utils::canonicalize_utf8(git_dir)
    }
}

/// Copy any tracked files from `from` into `to` that were skipped by `.gitignore` during the walk.
pub(crate) fn copy_missing_tracked_paths(
    from: &Utf8Path,
    to: &Utf8Path,
    tracked_paths: &[Utf8PathBuf],
) -> anyhow::Result<()> {
    for relative in tracked_paths {
        let destination = to.join(relative);
        if fs_err::symlink_metadata(&destination).is_ok() {
            continue;
        }
        if relative
            .ancestors()
            .skip(1)
            .any(|ancestor| !ancestor.as_str().is_empty() && from.join(ancestor).is_symlink())
        {
            continue;
        }
        let source = from.join(relative);
        let metadata = match fs_err::symlink_metadata(&source) {
            Ok(metadata) => metadata,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if metadata.is_dir() {
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs_err::create_dir_all(parent)?;
        }
        copy_entry(
            from,
            to,
            &source,
            &destination,
            metadata.file_type(),
            FileCopy::Copy,
        )?;
    }
    Ok(())
}

/// Materialize an isolated standalone `<temp_root>/.git/` directory backed read-only
/// by `backing_git_dir` (which may be bare or belong to a parent workspace).
///
/// The backing Git directory is never mutated: objects are shared read-only through
/// `objects/info/alternates`, while refs, config, `HEAD`, and `index` live exclusively
/// inside `<temp_root>/.git/`.
pub(crate) fn synthesize_isolated_git_dir(
    temp_root: &Utf8Path,
    backing_git_dir: &Utf8Path,
    worktree_git_dir: Option<&Utf8Path>,
    detached_head_commit: Option<&str>,
) -> anyhow::Result<()> {
    let common_dir = match worktree_git_dir {
        Some(wt) => resolve_git_common_dir(wt)?,
        None => resolve_git_common_dir(backing_git_dir)?,
    };

    let temp_git = temp_root.join(".git");
    if let Ok(meta) = fs_err::symlink_metadata(&temp_git) {
        if meta.is_dir() {
            fs_err::remove_dir_all(&temp_git)?;
        } else {
            fs_err::remove_file(&temp_git)?;
        }
    }

    let objects_info_dir = temp_git.join("objects").join("info");
    fs_err::create_dir_all(&objects_info_dir)?;
    write_alternates_file(&common_dir, &objects_info_dir)?;

    for subdir in ["refs", "info"] {
        let src = common_dir.join(subdir);
        if src.is_dir() {
            copy_raw_tree(&src, &temp_git.join(subdir))?;
        }
    }
    if !temp_git.join("refs").exists() {
        fs_err::create_dir_all(temp_git.join("refs").join("heads"))?;
        fs_err::create_dir_all(temp_git.join("refs").join("tags"))?;
    }
    for file in ["packed-refs", "config"] {
        let src = common_dir.join(file);
        if src.is_file() {
            fs_err::copy(&src, temp_git.join(file))?;
        }
    }

    // Write HEAD before running `git --git-dir ... config` so Git recognizes
    // `temp_git` as a valid repository directory.
    if let Some(commit) = detached_head_commit {
        fs_err::write(temp_git.join("HEAD"), format!("{commit}\n"))?;
    } else if let Some(wt) = worktree_git_dir
        && wt.join("HEAD").is_file()
    {
        fs_err::copy(wt.join("HEAD"), temp_git.join("HEAD"))?;
    } else {
        fs_err::copy(common_dir.join("HEAD"), temp_git.join("HEAD"))?;
    }

    // Normalize config in the isolated temp repo so bare backing stores
    // (e.g. `.jj/repo/store/git`) behave as normal working-tree Git repos.
    let status = Command::new("git")
        .arg("--git-dir")
        .arg(&temp_git)
        .args(["config", "core.bare", "false"])
        .status()
        .context("failed to set core.bare=false in isolated temp git repo")?;
    anyhow::ensure!(
        status.success(),
        "failed to set core.bare=false in `{temp_git}`"
    );
    drop(
        Command::new("git")
            .arg("--git-dir")
            .arg(&temp_git)
            .args(["config", "--unset-all", "core.worktree"])
            .output(),
    );

    if detached_head_commit.is_none()
        && let Some(wt) = worktree_git_dir
        && wt.join("index").is_file()
    {
        fs_err::copy(wt.join("index"), temp_git.join("index"))?;
    } else {
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(&temp_git)
            .arg("--work-tree")
            .arg(temp_root)
            .args(["read-tree", "HEAD"])
            .output()
            .context("failed to populate index in isolated temp git repo")?;
        anyhow::ensure!(
            output.status.success(),
            "failed to run `git read-tree HEAD` in `{temp_root}`: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    Ok(())
}

/// Ensure all tags known to jj are present in `<temp_git_dir>/refs/tags/`
/// without overwriting annotated Git tags that already peel to the same commit.
pub(crate) fn sync_jj_tags_into_git_dir(
    temp_git_dir: &Utf8Path,
    jj_tags: &[(String, String)],
) -> anyhow::Result<()> {
    let tags_dir = temp_git_dir.join("refs").join("tags");
    for (name, commit_id) in jj_tags {
        let rev_spec = format!("refs/tags/{name}^{{commit}}");
        let existing_matches = Command::new("git")
            .arg("--git-dir")
            .arg(temp_git_dir)
            .args(["rev-parse", "--verify", "--quiet", &rev_spec])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .is_some_and(|existing| existing.trim() == commit_id);
        if existing_matches {
            continue;
        }
        let ref_path = tags_dir.join(name);
        if let Some(parent) = ref_path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        fs_err::write(&ref_path, format!("{commit_id}\n"))?;
    }
    Ok(())
}

fn write_alternates_file(common_dir: &Utf8Path, objects_info_dir: &Utf8Path) -> anyhow::Result<()> {
    let backing_objects = crate::fs_utils::canonicalize_utf8(&common_dir.join("objects"))
        .with_context(|| format!("missing Git objects directory in `{common_dir}`"))?;
    let mut alternates = vec![backing_objects.clone()];
    let backing_alternates = backing_objects.join("info").join("alternates");
    if backing_alternates.is_file() {
        let content = fs_err::read_to_string(&backing_alternates)?;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let alt = Utf8Path::new(line);
            let resolved = if alt.is_absolute() {
                alt.to_path_buf()
            } else {
                backing_objects.join(alt)
            };
            if resolved.is_dir() {
                alternates.push(crate::fs_utils::canonicalize_utf8(&resolved).unwrap_or(resolved));
            }
        }
    }
    let alternates_body = alternates
        .iter()
        .map(Utf8PathBuf::as_path)
        .map(Utf8Path::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    fs_err::write(
        objects_info_dir.join("alternates"),
        format!("{alternates_body}\n"),
    )?;
    Ok(())
}

#[expect(clippy::filetype_is_file)] // only copy directories and regular files inside git metadata
fn copy_raw_tree(src: &Utf8Path, dst: &Utf8Path) -> anyhow::Result<()> {
    fs_err::create_dir_all(dst)?;
    for entry in fs_err::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = Utf8PathBuf::from_path_buf(entry.path())
            .map_err(|p| anyhow::anyhow!("non-UTF-8 path in git metadata: {}", p.display()))?;
        let name = src_path
            .file_name()
            .context("missing file name in git metadata")?;
        let dst_path = dst.join(name);
        if file_type.is_dir() {
            copy_raw_tree(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs_err::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::fs_utils::Utf8TempDir;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn ignored_tracked_paths_preserve_whitespace() {
        let source = Utf8TempDir::new().unwrap();
        let repo_dir = source.path().join("repo");
        fs_err::create_dir(&repo_dir).unwrap();
        let repo = git_cmd::Repo::init(&repo_dir);
        let paths = [" leading\tfile\n.txt", "trailing "];
        for path in paths {
            fs_err::write(repo_dir.join(path), "tracked contents").unwrap();
        }
        repo.add_all_and_commit("add tracked files").unwrap();
        fs_err::write(repo_dir.join(".gitignore"), "*\n").unwrap();
        repo.git(&["add", "-f", ".gitignore"]).unwrap();
        repo.commit("ignore files").unwrap();

        let destination = Utf8TempDir::new().unwrap();
        copy_dir(&repo_dir, destination.path()).unwrap();
        let copied_dir = destination.path().join("repo");
        for path in paths {
            assert_eq!(
                fs_err::read_to_string(copied_dir.join(path)).unwrap(),
                "tracked contents"
            );
        }
        assert_eq!(
            git_cmd::git_in_dir(&copied_dir, &["status", "--porcelain"]).unwrap(),
            ""
        );
    }

    #[test]
    fn tracked_files_are_copied_with_split_and_sparse_indexes() {
        for sparse in [false, true] {
            let source = Utf8TempDir::new().unwrap();
            let repo_dir = source.path().join("repo");
            fs_err::create_dir(&repo_dir).unwrap();
            let repo = git_cmd::Repo::init(&repo_dir);
            fs_err::create_dir(repo_dir.join("examples")).unwrap();
            fs_err::create_dir(repo_dir.join("excluded")).unwrap();
            fs_err::write(repo_dir.join("examples/Cargo.lock"), "tracked lockfile").unwrap();
            fs_err::write(repo_dir.join("excluded/tracked.txt"), "excluded contents").unwrap();
            repo.add_all_and_commit("add tracked files").unwrap();
            fs_err::write(repo_dir.join(".gitignore"), "examples/\n").unwrap();
            repo.add_all_and_commit("ignore examples").unwrap();
            if sparse {
                repo.git(&[
                    "sparse-checkout",
                    "set",
                    "--cone",
                    "--sparse-index",
                    "examples",
                ])
                .unwrap();
                assert!(!repo_dir.join("excluded").exists());
            } else {
                repo.git(&["update-index", "--split-index"]).unwrap();
            }
            fs_err::write(repo_dir.join("examples/untracked"), "ignored").unwrap();
            assert_eq!(repo.git(&["status", "--porcelain"]).unwrap(), "");

            let destination = Utf8TempDir::new().unwrap();
            copy_dir(&repo_dir, destination.path()).unwrap();
            let copied_dir = destination.path().join("repo");
            assert_eq!(
                fs_err::read_to_string(copied_dir.join("examples/Cargo.lock")).unwrap(),
                "tracked lockfile"
            );
            assert!(!copied_dir.join("examples/untracked").exists());
            assert_eq!(copied_dir.join("excluded").exists(), !sparse);
            assert_eq!(
                git_cmd::git_in_dir(&copied_dir, &["status", "--porcelain"]).unwrap(),
                ""
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn ignored_symlink_ancestors_preserve_tracked_deletions() {
        let source = Utf8TempDir::new().unwrap();
        let repo_dir = source.path().join("repo");
        fs_err::create_dir(&repo_dir).unwrap();
        let repo = git_cmd::Repo::init(&repo_dir);
        fs_err::create_dir_all(repo_dir.join("examples/nested")).unwrap();
        fs_err::write(repo_dir.join("examples/nested/tracked.txt"), "committed").unwrap();
        repo.add_all_and_commit("add tracked file").unwrap();
        fs_err::write(repo_dir.join(".gitignore"), "examples\n").unwrap();
        repo.add_all_and_commit("ignore examples").unwrap();

        let external_dir = source.path().join("external");
        fs_err::create_dir_all(external_dir.join("nested")).unwrap();
        fs_err::write(external_dir.join("nested/tracked.txt"), "external contents").unwrap();
        fs_err::remove_dir_all(repo_dir.join("examples")).unwrap();
        create_symlink("../external", repo_dir.join("examples")).unwrap();
        let source_status = repo.git(&["status", "--porcelain"]).unwrap();
        assert_eq!(source_status, "D examples/nested/tracked.txt");

        let destination = Utf8TempDir::new().unwrap();
        copy_dir(&repo_dir, destination.path()).unwrap();
        let copied_dir = destination.path().join("repo");
        let copied_repo = git_cmd::Repo::new(&copied_dir).unwrap();
        assert_eq!(
            copied_repo.git(&["status", "--porcelain"]).unwrap(),
            source_status
        );
        assert!(!copied_dir.join("examples").exists());
    }

    #[test]
    fn tracked_files_are_copied_despite_ignore_rules() {
        for (ignore_file, pattern) in [
            (".gitignore", "Cargo.lock"),
            (".gitignore", "examples/"),
            (".git/info/exclude", "examples/"),
        ] {
            let source = Utf8TempDir::new().unwrap();
            let repo_dir = source.path().join("repo");
            fs_err::create_dir(&repo_dir).unwrap();
            let repo = git_cmd::Repo::init(&repo_dir);
            fs_err::create_dir(repo_dir.join("examples")).unwrap();
            for path in ["examples/Cargo.lock", "examples/space and [brackets].txt"] {
                fs_err::write(repo_dir.join(path), "tracked contents").unwrap();
            }
            repo.add_all_and_commit("add tracked files").unwrap();
            fs_err::write(repo_dir.join(ignore_file), format!("{pattern}\ntarget/\n")).unwrap();
            if ignore_file == ".gitignore" {
                repo.add_all_and_commit("ignore generated files").unwrap();
            }
            fs_err::create_dir(repo_dir.join("target")).unwrap();
            fs_err::write(repo_dir.join("target/output"), "ignored").unwrap();
            fs_err::create_dir(repo_dir.join("examples/untracked")).unwrap();
            fs_err::write(repo_dir.join("examples/untracked/Cargo.lock"), "ignored").unwrap();
            assert_eq!(repo.git(&["status", "--porcelain"]).unwrap(), "");

            let destination = Utf8TempDir::new().unwrap();
            copy_dir(&repo_dir, destination.path()).unwrap();
            let copied_dir = destination.path().join("repo");
            let copied_repo = git_cmd::Repo::new(&copied_dir).unwrap();
            assert_eq!(copied_repo.git(&["status", "--porcelain"]).unwrap(), "");
            for path in ["examples/Cargo.lock", "examples/space and [brackets].txt"] {
                assert_eq!(
                    fs_err::read_to_string(copied_dir.join(path)).unwrap(),
                    "tracked contents"
                );
            }
            assert!(!copied_dir.join("target").exists());
            assert!(!copied_dir.join("examples/untracked/Cargo.lock").exists());
        }
    }

    #[test]
    fn ignored_tracked_files_preserve_working_tree_changes() {
        let source = Utf8TempDir::new().unwrap();
        let repo_dir = source.path().join("repo");
        fs_err::create_dir(&repo_dir).unwrap();
        let repo = git_cmd::Repo::init(&repo_dir);
        fs_err::create_dir(repo_dir.join("examples")).unwrap();
        fs_err::write(repo_dir.join("examples/Cargo.lock"), "committed").unwrap();
        fs_err::write(repo_dir.join("examples/deleted"), "committed").unwrap();
        create_symlink("missing", repo_dir.join("examples/link")).unwrap();
        repo.add_all_and_commit("add tracked files").unwrap();
        fs_err::write(repo_dir.join(".gitignore"), "examples/\n").unwrap();
        repo.add_all_and_commit("ignore examples").unwrap();
        fs_err::write(repo_dir.join("examples/Cargo.lock"), "modified").unwrap();
        fs_err::remove_file(repo_dir.join("examples/deleted")).unwrap();
        fs_err::write(repo_dir.join("examples/staged"), "staged").unwrap();
        repo.git(&["add", "-f", "examples/staged"]).unwrap();
        fs_err::write(repo_dir.join("examples/staged"), "modified after staging").unwrap();

        let destination = Utf8TempDir::new().unwrap();
        copy_dir(&repo_dir, destination.path()).unwrap();
        let copied_dir = destination.path().join("repo");
        let copied_repo = git_cmd::Repo::new(&copied_dir).unwrap();
        assert_eq!(
            copied_repo.git(&["status", "--porcelain"]).unwrap(),
            repo.git(&["status", "--porcelain"]).unwrap()
        );
        assert_eq!(
            fs_err::read_to_string(copied_dir.join("examples/Cargo.lock")).unwrap(),
            "modified"
        );
        assert_eq!(
            fs_err::read_to_string(copied_dir.join("examples/staged")).unwrap(),
            "modified after staging"
        );
        assert!(!copied_dir.join("examples/deleted").exists());
        assert_eq!(
            fs_err::read_link(copied_dir.join("examples/link")).unwrap(),
            Path::new("missing")
        );
    }

    #[test]
    fn tracked_directory_replaced_by_file_is_copied() {
        let source = Utf8TempDir::new().unwrap();
        let repo_dir = source.path().join("repo");
        fs_err::create_dir(&repo_dir).unwrap();
        let repo = git_cmd::Repo::init(&repo_dir);
        fs_err::create_dir(repo_dir.join("examples")).unwrap();
        fs_err::write(repo_dir.join("examples/tracked.txt"), "committed").unwrap();
        repo.add_all_and_commit("add tracked file").unwrap();
        fs_err::remove_dir_all(repo_dir.join("examples")).unwrap();
        fs_err::write(repo_dir.join("examples"), "replacement").unwrap();

        let destination = Utf8TempDir::new().unwrap();
        copy_dir(&repo_dir, destination.path()).unwrap();
        let copied_dir = destination.path().join("repo");
        let copied_repo = git_cmd::Repo::new(&copied_dir).unwrap();
        assert_eq!(
            fs_err::read_to_string(copied_dir.join("examples")).unwrap(),
            "replacement"
        );
        assert_eq!(
            copied_repo.git(&["status", "--porcelain"]).unwrap(),
            repo.git(&["status", "--porcelain"]).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn ignored_tracked_file_replaced_by_directory_preserves_deletion() {
        let source = Utf8TempDir::new().unwrap();
        let repo_dir = source.path().join("repo");
        fs_err::create_dir(&repo_dir).unwrap();
        let repo = git_cmd::Repo::init(&repo_dir);
        fs_err::write(repo_dir.join("generated"), "committed").unwrap();
        repo.add_all_and_commit("add tracked file").unwrap();
        fs_err::write(repo_dir.join(".gitignore"), "generated\n").unwrap();
        repo.add_all_and_commit("ignore generated file").unwrap();

        fs_err::remove_file(repo_dir.join("generated")).unwrap();
        fs_err::create_dir(repo_dir.join("generated")).unwrap();
        fs_err::write(repo_dir.join("generated/untracked"), "ignored").unwrap();
        let external_file = source.path().join("external");
        fs_err::write(&external_file, "external contents").unwrap();
        create_symlink(&external_file, repo_dir.join("generated/link")).unwrap();
        let source_status = repo.git(&["status", "--porcelain"]).unwrap();
        assert_eq!(source_status, "D generated");

        let destination = Utf8TempDir::new().unwrap();
        copy_dir(&repo_dir, destination.path()).unwrap();
        let copied_dir = destination.path().join("repo");
        assert!(!copied_dir.join("generated").exists());
        assert_eq!(
            git_cmd::git_in_dir(&copied_dir, &["status", "--porcelain"]).unwrap(),
            source_status
        );
    }

    #[test]
    fn file_deleted_during_copy_is_ignored() {
        let source = Utf8TempDir::new().unwrap();
        let source_file = source.path().join("transient.lock");
        fs_err::write(&source_file, "lock").unwrap();
        let file_type = fs_err::symlink_metadata(&source_file).unwrap().file_type();
        fs_err::remove_file(&source_file).unwrap();

        let destination = Utf8TempDir::new().unwrap();
        let destination_file = destination.path().join("transient.lock");
        // Git also deletes loose objects concurrently when it packs them.
        for file_copy in [FileCopy::Copy, FileCopy::HardLinkOrCopy] {
            copy_entry(
                source.path(),
                destination.path(),
                &source_file,
                &destination_file,
                file_type,
                file_copy,
            )
            .unwrap();
        }

        assert!(!destination_file.exists());
    }

    #[test]
    fn hard_link_or_copy_keeps_existing_destination() {
        let temp = Utf8TempDir::new().unwrap();
        let source = temp.path().join("source");
        fs_err::write(&source, "contents").unwrap();
        let destination = temp.path().join("destination");
        hard_link_or_copy(&source, &destination).unwrap();

        // The destination is now a hard link of the source, so copying over it
        // would truncate the source as well.
        let error = hard_link_or_copy(&source, &destination).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs_err::read_to_string(source).unwrap(), "contents");
    }

    #[test]
    fn ignored_tracked_submodule_files_are_copied() {
        for pattern in ["", "examples/\n"] {
            let source = Utf8TempDir::new().unwrap();
            let submodule_dir = source.path().join("submodule");
            fs_err::create_dir(&submodule_dir).unwrap();
            let submodule = git_cmd::Repo::init(&submodule_dir);
            fs_err::write(submodule_dir.join("Cargo.lock"), "tracked lockfile").unwrap();
            create_symlink("missing", submodule_dir.join("link")).unwrap();
            submodule.add_all_and_commit("add tracked files").unwrap();
            fs_err::write(submodule_dir.join(".gitignore"), "Cargo.lock\ntarget/\n").unwrap();
            submodule.add_all_and_commit("ignore build files").unwrap();

            let repo_dir = source.path().join("repo");
            fs_err::create_dir(&repo_dir).unwrap();
            let repo = git_cmd::Repo::init(&repo_dir);
            repo.git(&[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                submodule_dir.as_str(),
                "examples",
            ])
            .unwrap();
            fs_err::write(repo_dir.join(".gitignore"), pattern).unwrap();
            repo.add_all_and_commit("add submodule").unwrap();
            fs_err::create_dir(repo_dir.join("examples/target")).unwrap();
            fs_err::write(repo_dir.join("examples/target/output"), "ignored").unwrap();

            let destination = Utf8TempDir::new().unwrap();
            copy_dir(&repo_dir, destination.path()).unwrap();
            let copied_dir = destination.path().join("repo");
            let copied_repo = git_cmd::Repo::new(&copied_dir).unwrap();
            assert_eq!(copied_repo.git(&["status", "--porcelain"]).unwrap(), "");
            assert_eq!(
                fs_err::read_to_string(copied_dir.join("examples/Cargo.lock")).unwrap(),
                "tracked lockfile"
            );
            assert_eq!(
                fs_err::read_link(copied_dir.join("examples/link")).unwrap(),
                Path::new("missing")
            );
            assert!(!copied_dir.join("examples/target").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn submodule_absolute_symlinks_preserve_outer_copy_root() {
        for (repo_ignore, submodule_ignore) in [
            ("", "link\n"),
            ("examples/\n", "link\n"),
            ("examples/\n", ""),
        ] {
            let source = Utf8TempDir::new().unwrap();
            let repo_dir = source.path().join("repo");
            fs_err::create_dir(&repo_dir).unwrap();
            let repo = git_cmd::Repo::init(&repo_dir);
            fs_err::write(repo_dir.join("shared"), "shared contents").unwrap();

            let submodule_dir = source.path().join("submodule");
            fs_err::create_dir(&submodule_dir).unwrap();
            let submodule = git_cmd::Repo::init(&submodule_dir);
            create_symlink(repo_dir.join("shared"), submodule_dir.join("link")).unwrap();
            submodule
                .add_all_and_commit("add absolute symlink")
                .unwrap();
            fs_err::write(submodule_dir.join(".gitignore"), submodule_ignore).unwrap();
            submodule.add_all_and_commit("add ignore rules").unwrap();
            repo.git(&[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                submodule_dir.as_str(),
                "examples",
            ])
            .unwrap();
            fs_err::write(repo_dir.join(".gitignore"), repo_ignore).unwrap();
            repo.add_all_and_commit("add submodule and shared file")
                .unwrap();
            assert_eq!(repo.git(&["status", "--porcelain"]).unwrap(), "");

            let destination = Utf8TempDir::new().unwrap();
            copy_dir(&repo_dir, destination.path()).unwrap();
            let copied_dir = destination.path().join("repo");
            let copied_link = copied_dir.join("examples/link");
            assert_eq!(
                fs_err::read_link(&copied_link).unwrap(),
                copied_dir.join("shared")
            );
            assert_eq!(
                fs_err::read_to_string(copied_link).unwrap(),
                "shared contents"
            );
        }
    }

    #[test]
    fn git_metadata_is_copied_despite_ignore_rules() {
        for patterns in [
            "tags",
            "tags\nlogs\nconfig\nindex\nobjects\ninfo\nhooks\ndescription\nrefs\nHEAD\npacked-refs",
            ".git\ntags",
        ] {
            let source = Utf8TempDir::new().unwrap();
            let repo_dir = source.path().join("repo");
            fs_err::create_dir(&repo_dir).unwrap();
            let repo = git_cmd::Repo::init(&repo_dir);
            repo.tag("v0.1.0", "Release v0.1.0").unwrap();
            repo.git(&["pack-refs", "--all"]).unwrap();
            repo.tag_lightweight("v0.2.0").unwrap();
            fs_err::write(repo_dir.join(".gitignore"), format!("{patterns}\ntarget\n")).unwrap();
            fs_err::write(repo_dir.join("tags"), "ctags index").unwrap();
            fs_err::create_dir(repo_dir.join("target")).unwrap();
            fs_err::write(repo_dir.join("target/build-output"), "ignored").unwrap();

            let destination = Utf8TempDir::new().unwrap();
            copy_dir(&repo_dir, destination.path()).unwrap();
            let copied_dir = destination.path().join("repo");
            let copied_repo = git_cmd::Repo::new(&copied_dir).unwrap();
            assert_eq!(
                copied_repo.get_all_tags(),
                repo.get_all_tags(),
                "{patterns}"
            );
            for tag in ["v0.1.0", "v0.2.0"] {
                assert_eq!(copied_repo.get_tag_commit(tag), repo.get_tag_commit(tag));
            }
            // Every metadata file must survive, including the index, config and objects.
            for entry in walkdir::WalkDir::new(repo_dir.join(".git")) {
                let entry = entry.unwrap();
                let relative = entry.path().strip_prefix(&repo_dir).unwrap();
                let copied = copied_dir.join(Utf8Path::from_path(relative).unwrap());
                if entry.file_type().is_dir() {
                    assert!(copied.is_dir(), "missing {copied} with {patterns}");
                } else {
                    assert_eq!(
                        fs_err::read(entry.path()).unwrap(),
                        fs_err::read(copied).unwrap()
                    );
                }
            }
            assert!(copied_dir.join("README.md").exists());
            assert!(copied_dir.join(".gitignore").exists());
            assert!(!copied_dir.join("tags").exists());
            assert!(!copied_dir.join("target").exists());
        }
    }

    #[test]
    fn git_file_is_copied_despite_ignore_rules() {
        let source = Utf8TempDir::new().unwrap();
        let repo_dir = source.path().join("repo");
        fs_err::create_dir(&repo_dir).unwrap();
        let git_dir = source.path().join("git-metadata");
        git_cmd::git_in_dir(&repo_dir, &["init", "--separate-git-dir", git_dir.as_str()]).unwrap();
        fs_err::write(repo_dir.join(".gitignore"), ".git\n").unwrap();

        let destination = Utf8TempDir::new().unwrap();
        copy_dir(&repo_dir, destination.path()).unwrap();
        assert_eq!(
            fs_err::read(destination.path().join("repo/.git")).unwrap(),
            fs_err::read(repo_dir.join(".git")).unwrap()
        );
    }

    #[test]
    fn copy_errors_are_reported() {
        let source = Utf8TempDir::new().unwrap();
        let dir = source.path().join("dir");
        fs_err::create_dir_all(dir.join("nested")).unwrap();
        let destination = Utf8TempDir::new().unwrap();
        // A file where the copy needs a directory fails one of the copying threads.
        fs_err::create_dir(destination.path().join("dir")).unwrap();
        fs_err::write(destination.path().join("dir/nested"), "not a directory").unwrap();

        let error = copy_dir(&dir, destination.path()).unwrap_err();
        assert!(format!("{error:?}").contains("nested"), "{error:?}");
    }

    #[test]
    fn git_objects_are_shared_without_altering_the_original() {
        let source = Utf8TempDir::new().unwrap();
        let repo_dir = source.path().join("repo");
        fs_err::create_dir(&repo_dir).unwrap();
        let repo = git_cmd::Repo::init(&repo_dir);
        // Commits can start a detached auto maintenance, which adds and removes
        // files such as `objects/maintenance.lock` while the objects are listed.
        repo.git(&["config", "maintenance.auto", "false"]).unwrap();
        repo.git(&["config", "gc.auto", "0"]).unwrap();
        // Cover both object formats: a pack and loose objects.
        repo.git(&["gc"]).unwrap();
        fs_err::write(repo_dir.join("loose"), "loose").unwrap();
        repo.add_all_and_commit("add loose objects").unwrap();
        let objects_dir = repo_dir.join(".git/objects");
        let objects: Vec<Utf8PathBuf> = walkdir::WalkDir::new(&objects_dir)
            .into_iter()
            .map(|entry| entry.unwrap())
            .filter(|entry| !entry.file_type().is_dir())
            .map(|entry| {
                let relative = entry.path().strip_prefix(&objects_dir).unwrap();
                Utf8Path::from_path(relative).unwrap().to_owned()
            })
            .collect();
        assert!(objects.iter().any(|object| object.starts_with("pack")));

        let destination = Utf8TempDir::new().unwrap();
        copy_dir(&repo_dir, destination.path()).unwrap();
        let copied_dir = destination.path().join("repo");
        let copied_objects_dir = copied_dir.join(".git/objects");
        for object in &objects {
            // The temporary directories are on the same file system.
            assert!(
                same_file::is_same_file(objects_dir.join(object), copied_objects_dir.join(object))
                    .unwrap(),
                "{object:?} isn't hard linked"
            );
        }

        let copied_repo = git_cmd::Repo::new(&copied_dir).unwrap();
        // Commit in the copy, like `release-pr` does. Git appends to the reflogs
        // in place, so this would alter the original if more than its objects
        // were hard linked.
        fs_err::write(copied_dir.join("loose"), "changed").unwrap();
        copied_repo.add_all_and_commit("change loose").unwrap();
        // Git deletes the shared object files of the copy when it repacks them.
        copied_repo.git(&["gc", "--prune=now"]).unwrap();
        assert!(
            objects
                .iter()
                .any(|object| !copied_objects_dir.join(object).exists())
        );
        // The original repository still has all its objects, unchanged, also
        // after the copy is deleted.
        drop(destination);
        repo.git(&["fsck", "--full", "--strict"]).unwrap();
        for object in &objects {
            assert!(objects_dir.join(object).is_file(), "{object:?} was deleted");
        }
    }

    #[test]
    fn is_dir_copied_correctly() {
        let temp = Utf8TempDir::new().unwrap();
        let subdir = "subdir";
        let subdir_path = temp.path().join(subdir);
        fs_err::create_dir(&subdir_path).unwrap();

        let file1 = subdir_path.join("file1");
        fs_err::write(&file1, "aaa").unwrap();
        let file2 = subdir_path.join("file2");
        create_symlink(&file1, file2).unwrap();

        let temp2 = Utf8TempDir::new().unwrap();
        copy_dir(subdir_path, temp2.path()).unwrap();
        let temp2_subdir = temp2.path().join(subdir);
        let new_file2 = temp2_subdir.join("file2");
        assert!(fs_err::symlink_metadata(&new_file2).unwrap().is_symlink());
        let link_target = fs_err::read_link(new_file2).unwrap();
        let file1_dest = temp2.path().join(subdir).join("file1");
        assert!(file1_dest.exists());
        assert_eq!(link_target, file1_dest);
    }

    #[test]
    fn is_symlink_created_if_file_exists() {
        let temp = tempfile::tempdir().unwrap();
        let file1 = temp.path().join("file1");
        let file2 = temp.path().join("file2");

        // file already exists
        fs_err::write(&file1, "aaa").unwrap();
        create_symlink(&file1, &file2).unwrap();
        let metadata = fs_err::symlink_metadata(&file2).unwrap();
        assert!(metadata.is_symlink());
        dbg!(metadata);
        let target = fs_err::read_link(file2).unwrap();
        assert_eq!(target, file1);
        assert_eq!(fs_err::read_to_string(target).unwrap(), "aaa");
        assert_eq!(fs_err::read_to_string(file1).unwrap(), "aaa");
    }

    #[test]
    fn is_symlink_created_before_file_exists() {
        let temp = tempfile::tempdir().unwrap();
        let file1 = temp.path().join("file1");
        let file2 = temp.path().join("file2");

        // file doesn't exist yet
        create_symlink(&file1, &file2).unwrap();
        fs_err::write(&file1, "aaa").unwrap();
        let metadata = fs_err::symlink_metadata(&file2).unwrap();
        assert!(metadata.is_symlink());
        dbg!(metadata);
        let target = fs_err::read_link(file2).unwrap();
        assert_eq!(target, file1);
        assert_eq!(fs_err::read_to_string(target).unwrap(), "aaa");
        assert_eq!(fs_err::read_to_string(file1).unwrap(), "aaa");
    }
}
