# Changelog

`rolling-plz` is a fork of `release-plz`. For changes before the fork, see the
[upstream CLI changelog](https://github.com/release-plz/release-plz/blob/f682d4f0a91ecdac36e6d3b44a25f2604e4fbe7e/CHANGELOG.md).

## [Unreleased]

## [0.1.2](https://github.com/rektide/rolling-plz/compare/rolling-plz-v0.1.1...rolling-plz-v0.1.2) - 2026-12-30

### Fixed

- *(update)* preserve out-of-repo relative path dependencies in temporary checkouts

## [0.1.1](https://github.com/rektide/rolling-plz/compare/rolling-plz-v0.1.0...rolling-plz-v0.1.1) - 2026-12-24

### Added

- Support both colocated and non-colocated Jujutsu (`jj`) workspaces (including secondary
  `jj workspace add` checkouts backed by a parent `.git` or `.jj/repo/store/git`) across
  `update`, `release`, and `release-pr` without mutating the parent Git repository.
- Read `jj tag set` tags natively via `jj tag list` and isolate `git_only` worktree
  reconstruction inside temporary repositories.
- Infer the `release-pr` base branch from a `jj` bookmark under a floating empty `@`
  (`jj new`), and add `--base-branch` / `[workspace] pr_base_branch` overrides.
- Support releasing against fork remotes other than `origin` via `--git-remote` /
  `[workspace] git_remote` and tracked `jj` bookmark remote inference.
- Detect and reject unrelated stub `.git` directories alongside `.jj` workspaces.

### Fixed

- *(update)* bump versions that only differ from the registry in build metadata
  ([upstream #3370](https://github.com/release-plz/release-plz/pull/3370))

## [0.1.0]

### Added

- Share a release sequence across a Rust workspace or a subset of crates with
  [`rolling_version_group`](https://github.com/rektide/rolling-plz#how-rolling-releases-work).
  Changed crates and their dependents take the same version. Other crates skip that release.
- Install `rolling-plz` alongside `release-plz`. The CLI reads `rolling-plz.toml`
  first and falls back to existing `release-plz.toml` configurations.
- Use the `rolling` Git tag or the `ghcr.io/rektide/rolling-plz:rolling` image
  for Linux on amd64 and arm64.
