# Changelog

`rolling_plz_core` is a fork of `release_plz_core`. For changes before the fork, see the
[upstream library changelog](https://github.com/release-plz/release-plz/blob/f682d4f0a91ecdac36e6d3b44a25f2604e4fbe7e/crates/release_plz_core/CHANGELOG.md).

## [Unreleased]

## [0.1.0]

### Added

- Configure a shared release sequence with `UpdateConfig::with_rolling_version_group`.
  The planner applies the largest required bump to the group's highest current version.
- Include direct and transitive dependents in the same rolling group, even when
  their normal or build dependency requirements already allow the new version.
- Update inherited dependency requirements in `[workspace.dependencies]` while
  keeping each crate's last release version in its own manifest.
