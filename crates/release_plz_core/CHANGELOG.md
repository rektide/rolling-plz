# Changelog

`rolling-plz-core` is a fork of `release_plz_core`. For changes before the fork, see the
[upstream library changelog](https://github.com/release-plz/release-plz/blob/f682d4f0a91ecdac36e6d3b44a25f2604e4fbe7e/crates/release_plz_core/CHANGELOG.md).

## [Unreleased]

## [0.2.0](https://github.com/rektide/rolling-plz/compare/rolling-plz-core-v0.1.2...rolling-plz-core-v0.2.0) - 2027-01-02

### Added

- Export `DEFAULT_ROLLING_VERSION_GROUP` and `DEFAULT_LOCKSTEP_VERSION_GROUP` sentinel group
  identifiers, add `UpdateConfig::version_group` / `UpdateConfig::with_version_group`, and
  add `PackageUpdateConfig::version_group()`.
- Add `rolling_plz_core::adopt` (`plan_adopt_workspace`, `WorkspaceAdoptPlan`,
  `ManifestAdoption`, `ManifestFieldChange`) to plan and apply `version.workspace = true`
  migration and caret internal normal/build path dependency requirements.

### Changed

- Improve the `version.workspace = true` diagnostic in rolling mode to point to
  `rolling-plz adopt` and `versioning = "lockstep"` / `"independent"`.

## [0.1.2](https://github.com/rektide/rolling-plz/compare/rolling-plz-core-v0.1.1...rolling-plz-core-v0.1.2) - 2026-12-30

### Fixed

- *(update)* preserve out-of-repo relative path dependencies in temporary checkouts

## [0.1.1](https://github.com/rektide/rolling-plz/compare/rolling-plz-core-v0.1.0...rolling-plz-core-v0.1.1) - 2026-12-24

### Added

- Add `jj` workspace discovery (`rolling_plz_core::jj`) supporting colocated,
  non-colocated, and secondary `jj workspace add` checkouts with stub-`.git` validation
  and native `jj tag list` syncing into isolated temporary Git repositories.
- Isolate `git_only` worktree reconstruction and `release` `cargo publish` inside
  temporary repositories backed by read-only Git object alternates (`ChangeReplay`
  supports chained `objects/info/alternates`).
- Add `UpdateRequest::with_git_remote`, `ReleaseRequest::with_git_remote`, and
  `ReleasePrRequest::with_base_branch` along with bookmark/remote inference for
  floating empty `@` commits in `jj`.

### Fixed

- *(update)* bump versions that only differ from the registry in build metadata
  ([upstream #3370](https://github.com/release-plz/release-plz/pull/3370))

## [0.1.0]

### Added

- Configure a shared release sequence with `UpdateConfig::with_rolling_version_group`.
  The planner applies the largest required bump to the group's highest current version.
- Include direct and transitive dependents in the same rolling group, even when
  their normal or build dependency requirements already allow the new version.
- Update inherited dependency requirements in `[workspace.dependencies]` while
  keeping each crate's last release version in its own manifest.
