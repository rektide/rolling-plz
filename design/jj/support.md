---
type: DesignInquiry
title: Jujutsu (jj) workspace support in rolling-plz
description: Problem statement, Git-assumption audit, and incremental design paths for running rolling-plz in Jujutsu workspaces.
resource: /design/jj/support.md
status: implemented
updated: { at: 2026-12-24, by: "model:google/gemini-neon#high" }
generated: { at: 2026-12-23, by: "model:google/gemini-neon#high" }
sources:
  - { resource: "agy://8cc2be32-8d72-4ed4-94be-9f342d519e93", title: "Requested Jujutsu support inquiry and technical conundrum write-up" }
  - { resource: "agy://b69fbb67-fe50-4b71-b77a-8a9a7259cf18", title: "Audited rolling-plz VCS assumptions and drafted design inquiry" }
  - { resource: "agy://9483bdb2-f33d-4a1c-b4a7-91e5cfa01273", title: "Implemented Tier 1 stub-git guard, Tier 2 Git-backed jj bridge, floating-@ bookmark PR inference, and fork git_remote support" }
  - { resource: /README.md, title: "rolling-plz overview and rolling version group workflow" }
  - { resource: /PUBLISHING.md, title: "Fork publishing procedure using jj tags" }
  - { resource: /crates/git_cmd/src/lib.rs, title: "Shell-out Git wrapper and rev-list, status, tag, and branch commands" }
  - { resource: /crates/release_plz_core/src/project.rs, title: "Project root discovery and temporary repository creation" }
  - { resource: /crates/release_plz_core/src/copy_dir.rs, title: "Temporary repository copying and .git/index assumptions" }
  - { resource: /crates/release_plz_core/src/next_ver.rs, title: "Next-version entry point, dirty/stash handling, and git_only worktree reconstruction" }
  - { resource: /crates/release_plz_core/src/command/update/mod.rs, title: "Update command orchestration and post-update cleanliness check" }
  - { resource: /crates/release_plz_core/src/command/update/updater.rs, title: "Path-filtered commit walking, historical checkouts, and diff calculation" }
  - { resource: /crates/release_plz_core/src/command/update/updater/history.rs, title: "Retained-change lineage pruning" }
  - { resource: /crates/release_plz_core/src/command/update/updater/history/replay.rs, title: "In-memory libgit2 ODB replay using Git objects directory" }
  - { resource: /crates/release_plz_core/src/command/release_pr/git.rs, title: "libgit2 GitRepo and temporary GitWorkTree lifecycle" }
  - { resource: /crates/release_plz_core/src/command/release_pr/mod.rs, title: "Release PR detached-HEAD guard and branch/commit flows" }
  - { resource: /crates/release_plz_core/src/command/release.rs, title: "Release command checkout, tag verification, and tag creation" }
  - { resource: /crates/release_plz_core/src/repo_url.rs, title: "Remote URL parsing from Git config" }
  - { resource: /crates/release_plz/src/args/repo_command.rs, title: "CLI remote URL discovery via git_cmd::Repo" }
---

# Jujutsu (`jj`) workspace support in `rolling-plz`

This document requests Jujutsu (`jj`) workspace support in `rolling-plz`, explains why `jj` workspaces collide structurally with `rolling-plz`'s Git-only assumptions, audits the exact VCS operations `rolling-plz` performs today, and outlines incremental design paths from defensive diagnostics to first-class VCS abstraction.

> [!NOTE]
> **Implementation update (2026-12-24):** Tier 1 (stub-`.git` validation using `--git-common-dir` so worktree-colocated secondary workspaces remain supported) and Tier 2 (Git-backed `jj` bridge via `.jj/repo` → `store/git_target` / `jj git root`, `jj tag list` native tag syncing, isolated `git_only` worktrees, floating empty `@` bookmark inference for `release-pr`, and `--git-remote` / `git_remote` + `--base-branch` / `pr_base_branch`) are now implemented in `crates/release_plz_core/src/jj.rs`, `copy_dir.rs`, `tmp_repo.rs`, and verified by `crates/release_plz/tests/all/jj.rs`. Tier 3 (native non-Git `jj` backend) remains open future work.

## Why this matters

`rolling-plz` is specifically valuable for multi-crate Rust workspaces that ship as one project—particularly workspaces using `rolling_version_group` and `git_only = true` while iterating locally before crates.io publication. In that workflow, developers run `rolling-plz update` locally to inspect which crates (`crate-a`, `crate-b`, etc.) roll forward, review generated manifest and changelog diffs, and tag or publish releases.

Jujutsu (`jj`) is increasingly common among Rust developers (indeed, [PUBLISHING.md](../../PUBLISHING.md) already documents tagging `rolling-plz` itself with `jj tag set`). Yet today, a workspace managed with `jj` cannot reliably run `rolling-plz update`, `rolling-plz release-pr`, or `rolling-plz release` locally:

- Non-colocated `jj` repositories and secondary `jj` workspaces fail outright or silently inspect the wrong Git repository.
- Even colocated `jj` + Git repositories hit working-copy mismatches (detached `HEAD`, auto-snapshotted `@`, and direct `git checkout` / worktree mutations).

As a result, `jj` users must either maintain a separate Git checkout purely to invoke `rolling-plz` or defer all version-bump previews and release operations to CI—undercutting the fast local workflow described in [README.md](../../README.md).

---

## The technical conundrum

The friction between `jj` and `rolling-plz` is not a missing CLI flag; it stems from four structural mismatches between `jj`'s repository and working-copy model and Git's.

### 1. Non-colocated `jj` repositories and secondary workspaces have no `.git`

A `jj` repository backed by Git stores its Git object database internally (typically under `.jj/repo/store/git`, referenced by `.jj/repo/store/git_target`) unless explicitly colocated. Even more commonly, developers create **secondary workspaces** via `jj workspace add` (for example, `~/src/my-workspace-feature/` alongside a primary repo at `~/repos/my-project/`):

```mermaid
flowchart LR
    secondary_ws["~/src/my-workspace-feature/ (Cargo workspace root, no .git)"]
    jj_repo_ptr[".jj/repo (pointer file: ../../repos/my-project/.jj/repo)"]
    primary_jj_repo["~/repos/my-project/.jj/repo/"]
    git_target["store/git_target (points to store/git or ../../../.git)"]
    git_store["Backing Git object store (often bare)"]

    secondary_ws --> jj_repo_ptr --> primary_jj_repo --> git_target --> git_store
```

In both non-colocated primary repos and **all** secondary `jj` workspaces (even when the primary workspace is colocated), **there is no `.git` directory or `.git` file in the working copy root**.

When `rolling-plz` runs inside `~/src/my-workspace-feature/`:

- `git rev-parse --show-toplevel` either fails (`not a git repository`) or walks upward into an unrelated ancestor directory that happens to contain `.git`.
- `git2::Repository::open(...)` (used by `git_only` tag reconstruction) fails immediately because the workspace root contains no `.git` entry.
- `git worktree` and `copy_dir` assume `.git` lives inside the discovered project root.

### 2. The stale, accidental, or stub `.git` trap

Because a non-colocated `jj` workspace has no `.git`, it is dangerously easy for a third-party tool, editor integration, test fixture, or accidental `git init` to create a minimal `.git/` directory beside `.jj/`.

When that happens, `rolling-plz` does **not** fail—it fails **silently**:

- `git rev-parse --show-toplevel` and `git2::Repository::open` succeed against the stub `.git/`.
- `rolling-plz` never notices `.jj/` and inspects the wrong repository entirely:
  - Every real source file may appear untracked/dirty, or
  - A synthetic 1-commit history with zero release tags may cause `rolling-plz` to treat established crates as initial releases, miss `git_only` release tags, and generate bogus version bumps or changelogs.

Silent misidentification is worse than a hard error because the generated manifest edits look plausible until someone notices the missing history or wrong version sequence.

### 3. Working-copy model mismatch (even in colocated mode)

Colocating `.git/` alongside `.jj/` solves repository discovery in a primary workspace, but it still collides with `rolling-plz`'s Git working-copy assumptions in four ways:

1. **Detached `HEAD` at `@-`:** In colocated mode, `jj` deliberately keeps Git's `HEAD` detached at the parent of the working-copy commit (`@-`), never pointing at a local Git branch.
   - `rolling-plz release-pr` explicitly checks `Repo::is_head_detached()` and aborts before contacting the forge (`release-pr requires a branch. Check out the target branch instead of a detached HEAD`).
   - `git_cmd::Repo::new` cannot read `@{upstream}` when `HEAD` is detached, so it falls back to remote `"origin"` and stores the commit hash as `original_branch`.
2. **No staging area and auto-snapshotted `@`:** `jj` has no Git index and automatically snapshots working-tree edits into the working-copy commit `@`.
   - From Git's perspective, any edits living in `@` look like unstaged or untracked dirty changes on top of `HEAD` (`@-`).
   - Running `rolling-plz update` fails the `is_clean()` gate unless `--allow-dirty` is passed.
   - Worse, passing `--allow-dirty` triggers `git stash push --include-untracked` inside `TempRepo` and then walks commit history from `HEAD` (`@-`). The edits in `@` are stashed away and **never analyzed** as part of the commit history or working snapshot during version calculation.
3. **Direct working-copy and ref mutations:**
   - `collect_git_only_packages` opens the user's real repository with `git2` and creates/deletes temporary Git branches and linked worktrees inside its `.git` metadata.
   - `rolling-plz release` runs `git checkout <commit>` and `git checkout -` directly on the workspace when aligning with a merged release PR, and may run `git tag` directly when `tag.gpgSign = true`.
   - In a colocated `jj` repo, mutating `HEAD`, the working tree, or local refs behind `jj`'s back causes `jj` to re-import Git state and potentially rewrite or snapshot `@` on the next `jj` command.
4. **Bookmarks vs. branches and tags:** `jj` bookmarks are named commit pointers without an active "checked-out branch" concept. Workflows that infer base branch or tracking remote from Git's current branch have no direct analogue in `jj` without inspecting bookmarks (such as those pointing at `@-` / `@` or `trunk()`) or accepting explicit configuration.

### 4. Compounding impact on `rolling_version_group` and `git_only`

Workspaces adopting `rolling-plz`'s signature feature—`rolling_version_group`—often start with `git_only = true` on pre-publication crates (`crate-a`, `crate-b`, `crate-c`) before publishing to crates.io. That combination exercises **every** sensitive Git surface simultaneously:

- `git2::Repository::open` and temporary worktrees for `git_only` tag reconstruction,
- `TempRepo` full-directory copying and `git status` cleanliness checks,
- `git rev-list` path-filtered walks and historical `git checkout` loops, and
- `git2::Odb` disk-alternate tree replays for retained-change pruning.

In a `jj` workspace, none of those steps know `.jj/` exists.

---

## Audit of `rolling-plz`'s current VCS surface

`rolling-plz` currently interacts with Git through two layers: a shell-out wrapper in [crates/git_cmd/src/lib.rs](../../crates/git_cmd/src/lib.rs) (`git_cmd::Repo` and `git_in_dir`) and direct `libgit2` (`git2`) calls in [crates/release_plz_core/src/command/release_pr/git.rs](../../crates/release_plz_core/src/command/release_pr/git.rs) and [crates/release_plz_core/src/command/update/updater/history/replay.rs](../../crates/release_plz_core/src/command/update/updater/history/replay.rs).

| VCS capability | Primary call sites | Concrete Git mechanism today | Failure mode in `jj` |
| --- | --- | --- | --- |
| **Root discovery & repo open** | [next_ver.rs](../../crates/release_plz_core/src/next_ver.rs), [project.rs](../../crates/release_plz_core/src/project.rs), [release.rs](../../crates/release_plz_core/src/command/release.rs), [repo_command.rs](../../crates/release_plz/src/args/repo_command.rs) | `git rev-parse --show-toplevel`, `Repo::new` (`@{upstream}` / `HEAD`), `git2::Repository::open` | Fails in non-colocated/secondary workspaces; silently opens ancestor or stub `.git` |
| **Isolation & cleanliness / dirty handling** | [project.rs](../../crates/release_plz_core/src/project.rs), [copy_dir.rs](../../crates/release_plz_core/src/copy_dir.rs), [tmp_repo.rs](../../crates/release_plz_core/src/tmp_repo.rs), [next_ver.rs](../../crates/release_plz_core/src/next_ver.rs), [update/mod.rs](../../crates/release_plz_core/src/command/update/mod.rs) | Copies project root + `.git` (`git --git-dir=.git ls-files`), `git status --porcelain`, `git stash push --include-untracked` | `copy_dir` has no `.git` to copy; colocated `@` edits look dirty and get stashed away |
| **Commit graph & path-filtered history walk** | [updater.rs](../../crates/release_plz_core/src/command/update/updater.rs), [history.rs](../../crates/release_plz_core/src/command/update/updater/history.rs), [replay.rs](../../crates/release_plz_core/src/command/update/updater/history/replay.rs), [git_cmd/src/lib.rs](../../crates/git_cmd/src/lib.rs) | `git rev-list --parents --date-order`, `--full-history`, `git log -1`, `git show --name-only`, `git rev-parse --git-path objects` + `git2::Odb` alternate | Walks from Git `HEAD` (`@-`) instead of `jj` tip; cannot resolve `objects` without `.git` |
| **Historical snapshots & `git_only` reconstruction** | [next_ver.rs](../../crates/release_plz_core/src/next_ver.rs), [release_pr/git.rs](../../crates/release_plz_core/src/command/release_pr/git.rs), [updater.rs](../../crates/release_plz_core/src/command/update/updater.rs) | `git2::Repository::worktree` + `checkout_tree` + `set_head_detached`; `git checkout --quiet <sha>` inside `TempRepo` | `GitRepo::open` fails without `.git`; `git2` worktree mutates `.git/worktrees` and local branches |
| **Tag discovery & creation** | [release_pr/git.rs](../../crates/release_plz_core/src/command/release_pr/git.rs), [updater.rs](../../crates/release_plz_core/src/command/update/updater.rs), [release.rs](../../crates/release_plz_core/src/command/release.rs) | `git2::Repository::tag_names` + `find_reference`, `git rev-list -n 1 <tag>`, `git tag -l`, `git tag -m` + `git push` | Misses unexported `jj` tags; fails without `.git`; direct `git tag` bypasses `jj` |
| **Branch/PR creation & remote URL** | [release_pr/mod.rs](../../crates/release_plz_core/src/command/release_pr/mod.rs), [github_graphql.rs](../../crates/release_plz_core/src/git/github_graphql.rs), [repo_url.rs](../../crates/release_plz_core/src/repo_url.rs), [repo_command.rs](../../crates/release_plz/src/args/repo_command.rs) | `is_head_detached()` guard, `git config --get remote.<r>.url`, `git checkout -b`, `git commit -s`, `git rebase`, `git push` / GraphQL `git status` diff | Unconditionally blocked in colocated `jj` due to detached `HEAD`; no branch name for PR base |

### Detailed breakdown by operation family

1. **Repository root discovery, isolation, and cleanliness:**
   - `root_repo_path_from_manifest_dir` in [next_ver.rs](../../crates/release_plz_core/src/next_ver.rs) runs `git rev-parse --show-toplevel` to establish `Project::root`.
   - `Project::get_repo` in [project.rs](../../crates/release_plz_core/src/project.rs) copies `self.root` into a `TempRepo` via `copy_dir` ([copy_dir.rs](../../crates/release_plz_core/src/copy_dir.rs)). `copy_directory` explicitly copies `.git` without ignore filtering (hard-linking `.git/objects`) and runs `git --git-dir=.git ls-files --stage -z` to preserve ignored tracked files.
   - `next_versions` checks `repository.repo.is_clean()` (`git status --porcelain`, ignoring `T ` typechanges). If dirty and `--allow-dirty` is set, it runs `git stash push --include-untracked` inside `TempRepo`.
   - After writing updated manifests, changelogs, and `Cargo.lock`, `update()` in [command/update/mod.rs](../../crates/release_plz_core/src/command/update/mod.rs) re-opens `Repo::new(local_repo_root)` and checks `is_clean().is_err()` to detect whether any files actually changed.

2. **Commit graph and path-filtered history walking:**
   - `Updater::get_packages_diffs` ([updater.rs](../../crates/release_plz_core/src/command/update/updater.rs)) runs `repository.checkout_head()` and `repository.current_commit_hash()`, then walks per-package history via `Repo::parents_at_paths` (`git rev-list --ignore-missing --parents --date-order --format=%B%x00 <head> ^<boundaries>... -- <paths...>`).
   - When an equal package snapshot is found, `Updater::get_package_diff` calls `Repo::ancestors_at_paths` (`git rev-list --full-history`) and registers boundaries with `RetainedChanges` ([history.rs](../../crates/release_plz_core/src/command/update/updater/history.rs)).
   - To resolve merge lineages without mutating the source repository, `ChangeReplay::new` ([replay.rs](../../crates/release_plz_core/src/command/update/updater/history/replay.rs)) locates the object database via `git rev-parse --git-path objects`, attaches it as a read-only disk alternate to an in-memory `git2::Odb` (falling back to `git cat-file -e` for partial clones), and runs in-memory 3-way tree merges (`merge_trees`).
   - `fill_commits` queries author/committer metadata via `Repo::get_commit_signatures` (`git log -1`).

3. **Historical snapshot inspection and `git_only` worktree reconstruction:**
   - During the walk in `Updater::get_package_diff`, each candidate commit is checked out into `TempRepo` via `git checkout --quiet <sha>` so Cargo can list packaged files (`cargo package --list`), compare file contents and READMEs against the released package, and match files touched by `Repo::files_of_current_commit` (`git show --oneline --name-only --pretty=format:`).
   - For `git_only` packages, `collect_git_only_packages` in [next_ver.rs](../../crates/release_plz_core/src/next_ver.rs) opens the **original** repository directly via `GitRepo::open(input.local_manifest_dir()?)` ([release_pr/git.rs](../../crates/release_plz_core/src/command/release_pr/git.rs)). For each distinct release commit, it calls `GitRepo::temp_worktree` (`git2::Repository::worktree`), checks out the tagged commit (`checkout_tree` + `set_head_detached`), runs `cargo metadata --no-deps`, and snapshots `Cargo.lock`. On `Drop`, `GitWorkTree` deletes the temporary branch and prunes the worktree from the original repository's `.git` metadata.

4. **Tag discovery and creation:**
   - `git_only` discovery reads tags through `git2` (`tag_names`, `find_reference("refs/tags/<tag>")`, peeled to a commit).
   - `Updater::get_diff` resolves the current version's tag via `Repo::get_tag_commit` (`git rev-list -n 1 <tag>`).
   - `release()` ([command/release.rs](../../crates/release_plz_core/src/command/release.rs)) checks `Repo::tag_exists` (`git tag -l`), inspects `git config --default false --get tag.gpgSign`, and either runs `git tag -m ...` + `git push` locally or creates the tag through the forge API using `current_commit_hash()`.

5. **Branch/PR creation and remote URL detection:**
   - `RepoCommand::get_repo_url` ([repo_command.rs](../../crates/release_plz/src/args/repo_command.rs)) and `RepoUrl::from_repo` ([repo_url.rs](../../crates/release_plz_core/src/repo_url.rs)) determine the hosting forge URL by running `git config --get remote.<original_remote>.url`.
   - `release_pr()` ([command/release_pr/mod.rs](../../crates/release_plz_core/src/command/release_pr/mod.rs)) guards on `!Repo::is_head_detached()?`, copies the repo to a temp directory, runs `update()`, and publishes changes either via GitHub's GraphQL API ([github_graphql.rs](../../crates/release_plz_core/src/git/github_graphql.rs), which reads `git status --porcelain` and `HEAD`) or via Git CLI (`checkout -b`, `add`, `commit -s`, `stash`, `reset --hard`, `fetch`, `rebase`, `push --force-with-lease`).

### An encouraging architectural observation

Although Git assumptions are woven throughout `release_plz_core`, two existing design choices make `jj` support much more tractable than it first appears:

- `rolling-plz` already tries hard to avoid mutating the user's working tree during analysis (`TempRepo` and in-memory `ChangeReplay` via read-only `git2::Odb` disk alternates).
- Almost all Git CLI calls already pass through `crates/git_cmd`, and `git_only` worktree management is concentrated in [command/release_pr/git.rs](../../crates/release_plz_core/src/command/release_pr/git.rs) and [next_ver.rs](../../crates/release_plz_core/src/next_ver.rs).

---

## Proposed incremental design paths

The tiers below are presented as **design inquiry and incremental options**, ordered from lowest risk to most complete. Each tier delivers standalone value without locking `rolling-plz` out of the next.

### Tier 1: Defensive detection and actionable diagnostics

**Goal:** Eliminate silent misidentification and cryptic failures in `jj` workspaces without changing the underlying Git engine.

**Mechanism:**

Before invoking `git rev-parse --show-toplevel` or `git2::Repository::open`, walk upward from `manifest_dir` to detect `.jj` alongside `.git` and classify the workspace:

1. **Non-colocated `jj` workspace (including secondary workspaces):** `.jj` is found at directory `D`, and no `.git` exists at `D` (even if an unrelated `.git` exists in an ancestor above `D`).
   - Fail loudly instead of falling through to an ancestor `.git` or a bare `not a git repository` error.
   - Report the detected `jj` workspace root `D` and explain the current limitation and workaround (e.g., running from a colocated checkout or CI until Tier 2/3 lands).
2. **Stub / mismatched `.git` beside `.jj`:** Both `.jj` and `.git` exist at directory `D`, **but** `.jj` is not colocated with that `.git`:
   - If `D/.jj/repo` is a regular file (a secondary `jj` workspace pointer), any `D/.git` is guaranteed to be a stray/stub repository.
   - If `D/.jj/repo` is a directory, read `D/.jj/repo/store/git_target` and canonicalize it relative to `D/.jj/repo/store/`. If it does not resolve to `D/.git`, then `D/.git` is a stray/stub repo rather than `jj`'s backing Git store.
   - Fail loudly with a diagnostic naming both `D/.jj` and the unrelated `D/.git` so the user does not receive silently fabricated release plans.
3. **Colocated `jj` working-copy caveats:** When `D/.jj` is legitimately colocated with `D/.git`:
   - In `release-pr`, when `is_head_detached()` triggers in a colocated `jj` repo, tailor the error message to explain that `jj` keeps Git's `HEAD` detached at `@-` rather than telling the user to run `git checkout` (which fights `jj`).
   - In `update`, when `is_clean()` fails in a colocated `jj` repo, note that edits in `@` appear uncommitted to Git until finalized (e.g., `jj new` / `jj commit`).

**Tradeoffs:**
- Very small code footprint and zero new dependencies.
- Prevents the worst failure mode (silent corruption/wrong-repo reads from stub `.git` directories).
- Does **not** enable running `rolling-plz` directly in non-colocated or secondary `jj` workspaces.

---

### Tier 2: Git-backed `jj` bridge

**Goal:** Run `rolling-plz update` (including `git_only = true` and `rolling_version_group`), `release`, and `release-pr` directly inside non-colocated and secondary `jj` workspaces by bridging to `jj`'s backing Git store—without mutating the user's `jj` working copy.

**Why this has high leverage:** In practice, nearly all `jj` workspaces in the Rust ecosystem use `jj`'s Git backend. Every commit in the `jj` DAG already corresponds to a real Git commit object in the backing Git object store.

**Proposed resolution flow:**

```mermaid
flowchart TD
    manifest["manifest_dir (e.g. ~/src/my-workspace-feature/crates/crate-a)"]
    jj_root["Find nearest .jj/ -> workspace_root"]
    repo_ptr{".jj/repo is file?"}
    follow_ptr["Read pointer path (e.g. ../../repos/my-project/.jj/repo)"]
    direct_repo["Use workspace_root/.jj/repo"]
    git_target["Read store/git_target relative to store/"]
    git_store["Backing Git store (bare store/git or colocated .git)"]
    jj_query["Query jj for tip (@ / @-), dirty state, tags, bookmarks, remote URL"]
    isolated_wt["Materialize isolated temp Git worktree or clone at resolved commit OID"]

    manifest --> jj_root --> repo_ptr
    repo_ptr -- "yes (secondary workspace)" --> follow_ptr --> git_target
    repo_ptr -- "no (primary repo)" --> direct_repo --> git_target
    git_target --> git_store
    jj_root --> jj_query
    git_store --> isolated_wt
    jj_query --> isolated_wt
```

**Concrete pieces needed:**

1. **Backing store resolution:**
   - Locate `workspace_root` (nearest ancestor containing `.jj/`).
   - Resolve `jj_repo_dir`: if `workspace_root/.jj/repo` is a directory, use it; if it is a file, read its UTF-8 path and resolve it relative to `workspace_root/.jj/` (matching `jj`'s own workspace pointer semantics).
   - Inspect `jj_repo_dir/store/type` (verify `"git"`) and read `jj_repo_dir/store/git_target` relative to `jj_repo_dir/store/` to locate the backing Git directory (`git_dir`), whether bare (`.../store/git`) or colocated (`.../.git`).
2. **Read-only workspace state & tip resolution via `jj`:**
   - Avoid assuming Git's `HEAD` matches the current workspace—in a secondary workspace or non-colocated repo, the backing Git store's `HEAD` is either unrelated (pointing to another workspace's `@-`) or bare/unused.
   - Ask `jj` (with `--ignore-working-copy` only if read-only, or normal snapshot so recent edits are reflected) for:
     - the current workspace's working-copy commit ID (`@`) and parent commit ID (`@-`),
     - whether `@` is empty (clean working copy vs. pending edits),
     - remote URLs (`jj git remote list`) when `repo_url` is not explicitly configured, and
     - tags / bookmarks when needed (so tags created in `jj` before an explicit `jj git export` are not missed).
3. **Isolated analysis without mutating `.jj` or the backing store:**
   - Instead of copying `workspace_root/.git` (which does not exist), create `TempRepo` by initializing a temporary Git repository/worktree backed by `git_dir` (for example, via read-only object alternates or a local `--shared` clone / detached worktree in `TempDir`) checked out at the resolved tip commit OID.
   - Because the backing Git store may be **bare**, `TempRepo` and `collect_git_only_packages` must not assume `git_dir` has a working tree or mutate `git_dir/refs/heads` with temporary worktree branches. Using a temporary standalone Git directory with `objects/info/alternates` pointing to `git_dir/objects` (similar to what `ChangeReplay` in [replay.rs](../../crates/release_plz_core/src/command/update/updater/history/replay.rs) already does!) keeps `git_dir` strictly read-only—no stale worktree registrations, no temporary branches, and zero risk of racing with concurrent `jj` commands.
   - Run the existing `Updater` history walk, `ChangeReplay`, and `git_only` `ReconstructedWorkspace` checks inside those isolated temp checkouts, then apply the resulting manifest, `Cargo.lock`, and changelog writes back to `workspace_root` (where `jj` naturally snapshots them on the next `jj` command).
4. **Decoupling `release-pr` and `release` from Git's `HEAD`:**
   - Allow `release-pr` to accept an explicit base branch (or infer a bookmark pointing at `@-` / `trunk()`) rather than requiring a non-detached Git `HEAD`.
   - For `release`, avoid running `git checkout <commit>` directly inside `workspace_root`; either refuse in-place checkout when a different commit is required or operate in an isolated checkout, and create tags via forge API (already the default when `tag.gpgSign` is false) or `jj tag set` + `jj git push` when local tagging is requested.

**Tradeoffs:**
- Reuses almost all of `rolling-plz`'s battle-tested Git history walk (`rev-list --parents --date-order`), `RetainedChanges` / `ChangeReplay` 3-way merge pruning, and `git_only` reconstruction logic.
- Works across colocated primary repos, non-colocated primary repos, and secondary `jj` workspaces alike.
- Still assumes a Git-backed `jj` store (not native/non-Git `jj` backends) and relies on `jj`'s internal store layout (`.jj/repo` and `store/git_target`), which should be treated as an implementation boundary behind a small detector module or queried via `jj` CLI where `jj` exposes stable subcommands (`jj workspace root`, `jj git root`). Note: `jj git root` directly prints the backing Git directory in recent `jj` versions, which avoids hard-coding `.jj/repo/store/git_target` parsing when the `jj` binary is available!

---

### Tier 3: First-class VCS abstraction and native `jj` backend

**Goal:** Replace direct `git_cmd::Repo` and `git2::Repository` coupling across `release_plz_core` with a pluggable VCS backend trait that treats Git and `jj` as equal peers.

**Proposed capability boundary (`VcsRepo` / `VcsBackend`):**

Based on the audit above, `release_plz_core` only needs a focused set of VCS primitives:

1. **Workspace & metadata discovery:**
   - `workspace_root()` -> `Utf8PathBuf`
   - `head_revision()` -> `RevisionId` (commit SHA in Git; commit ID of `@-` or `@` in `jj`)
   - `remote_url(remote)` -> `Option<String>`
   - `default_branch_or_bookmark()` -> `Option<String>`
2. **Working-copy status:**
   - `is_clean()` / `changed_files()` (excluding typechanges where appropriate)
3. **Commit graph & path-filtered queries:**
   - `parents_at_paths(tip, exclude, paths, limit)` -> `Vec<HistoryCommit>`
   - `ancestors_at_paths(rev, exclude, paths)` -> `Vec<RevisionId>`
   - `is_ancestor(maybe_ancestor, descendant)` -> `bool`
   - `commit_signatures(rev)` -> `CommitSignatures`
   - `files_changed_in(rev)` -> `HashSet<Utf8PathBuf>`
4. **Snapshot materialization (replacing mutable `checkout` loops):**
   - `materialize_revision(rev, dest_dir)` -> checked-out/exported tree at `dest_dir` (used for `git_only` `ReconstructedWorkspace` and historical `cargo package --list` / equality checks)
   - `retained_change_oracle(...)` -> optional merge-replay check (Git ODB replay on Git-backed repos; `jj` tree-merge semantics on native `jj`)
5. **Tags & release publishing primitives:**
   - `list_tags()`, `tag_commit(tag)`, `tag_exists(tag)`
   - `create_tag(name, message, rev)` (when not delegated to the forge API)
   - `publish_release_branch(...)` (when not delegated to the forge API)

**Two implementation options for the `jj` backend:**

| Approach | Strengths | Weaknesses |
| --- | --- | --- |
| **`jj` CLI wrapper** (sibling crate to `git_cmd`, e.g., `jj_cmd`) | Zero heavy crate dependencies; mirrors `git_cmd`'s architecture; automatically respects the user's installed `jj` version, config, and backend plugins; easy to test via CLI fixtures | Process-spawn overhead on per-commit queries (mitigated by bulk `jj log -T ...` templates); depends on CLI output/template stability; still needs a strategy for `ChangeReplay` |
| **Embedded `jj-lib`** | Direct typed access to `Workspace`, revset evaluation, merged trees, and `jj`'s own 3-way merge engine (which maps naturally to `RetainedChanges`); no subprocess overhead | Heavy transitive dependency tree; `jj-lib` is pre-1.0 with frequent breaking API changes; version skew if the user's `jj` CLI uses a newer store/op-log format than the compiled-in `jj-lib` |

Given `rolling-plz`'s existing subprocess-first design in `git_cmd` and the risk of on-disk format skew with `jj-lib`, a **`jj` CLI wrapper (`jj_cmd`)**—optionally combined with Tier 2's read-only Git ODB alternate for `ChangeReplay` when the backend is Git—is likely the more maintainable first native backend.

---

## Open questions for design resolution

Before committing to Tier 2 or Tier 3 implementation work, several semantic choices should be decided explicitly:

1. **What is the "current revision" in `jj` (`@` vs. `@-`)?**
   In `jj`, a clean checkout commonly sits on an **empty** `@` whose parent `@-` is the last committed change; conversely, developers also keep live work inside a **non-empty** `@` (sometimes already described, sometimes not).
   - Should an empty `@` count as clean and analyze `@-` as the tip?
   - Should a non-empty `@` fail cleanliness unless `--allow-dirty` is passed (and with `--allow-dirty`, should `@` itself be analyzed as the tip rather than stashed away)?
   - Should an explicit `--rev <revset>` option allow targeting any revision directly (e.g., `@-`, `main`, or `@`)?

2. **How should `rolling-plz update` interact with `@` when writing changes?**
   In `jj`, writing updated `Cargo.toml`, `Cargo.lock`, and `CHANGELOG.md` files into the working copy causes `jj` to snapshot those edits into `@` automatically on the next `jj` invocation. That fits the local `rolling-plz update` -> review diff -> commit workflow well, provided the post-update change check in [command/update/mod.rs](../../crates/release_plz_core/src/command/update/mod.rs) asks `jj` (rather than `git status`) whether anything changed. Should `rolling-plz` leave those edits in `@` without running `jj commit` (mirroring how it leaves unstaged edits in Git)?

3. **Tag and bookmark visibility in non-colocated repos:**
   In a non-colocated `jj` repo, tags created with `jj tag set` exist in `jj`'s operation view even if `jj git export` has not been run. Should Tier 2 query tags and bookmarks through `jj` CLI (and resolve them to Git commit IDs) rather than reading `refs/tags/*` directly from the backing Git store?

4. **Base branch selection for `release-pr`:**
   Because `jj` has no checked-out Git branch, how should `release-pr` determine `base_branch`? Candidate priority order:
   1. Explicit CLI flag or config option (e.g., `--base-branch`),
   2. Unique local/tracked bookmark pointing at the analyzed tip (`@-` or `@`),
   3. `trunk()` remote bookmark name if unambiguously resolved.

5. **Isolating `git_only` worktrees from bare backing stores:**
   `collect_git_only_packages` currently calls `git2::Repository::worktree` on the user's repo, which writes branch refs and worktree metadata into `.git`. Refactoring temporary reconstruction to use a read-only object alternate (or detached ephemeral checkout) would both make Tier 2 safe against bare `.jj/repo/store/git` stores and eliminate side effects on normal Git repositories as well.
