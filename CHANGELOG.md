# Changelog

`rolling-plz` is a fork of `release-plz`. For changes before the fork, see the
[upstream CLI changelog](https://github.com/release-plz/release-plz/blob/f682d4f0a91ecdac36e6d3b44a25f2604e4fbe7e/CHANGELOG.md).

## [Unreleased]

## [0.1.0]

### Added

- Share a release sequence across a Rust workspace or a subset of crates with
  [`rolling_version_group`](https://github.com/rektide/rolling-plz#how-rolling-releases-work).
  Changed crates and their dependents take the same version. Other crates skip that release.
- Install `rolling-plz` alongside `release-plz`. The CLI reads `rolling-plz.toml`
  first and falls back to existing `release-plz.toml` configurations.
- Use the `rolling` Git tag or the `ghcr.io/rektide/rolling-plz:rolling` image
  for Linux on amd64 and arm64.
