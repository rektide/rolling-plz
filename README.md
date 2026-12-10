# rolling-plz

[![Crates.io](https://img.shields.io/crates/v/rolling-plz.svg)](https://crates.io/crates/rolling-plz)
[![CI](https://github.com/rektide/rolling-plz/workflows/CI/badge.svg)](https://github.com/rektide/rolling-plz/actions)

`rolling-plz` is a fork of [release-plz](https://github.com/release-plz/release-plz) that adds support for **sparse rolling version groups** (`rolling_version_group`) and installs cleanly alongside upstream `release-plz`.

Like upstream `release-plz`, `rolling-plz` automates Rust releases:

- CHANGELOG generation (with [git-cliff](https://git-cliff.org)).
- Publishing to a cargo registry (`crates.io` by default).
- Version bumps in `Cargo.toml` based on [Conventional Commits](https://www.conventionalcommits.org/) and [cargo-semver-checks](https://github.com/obi1kenobi/cargo-semver-checks).
- Release Pull Requests that stay up-to-date as commits land.

## What `rolling-plz` adds

### Sparse `rolling_version_group`

Configure `rolling_version_group = "<group>"` in `[workspace]` or `[[package]]` (in `rolling-plz.toml` or `release-plz.toml`):

- Anchors each rolling group's shared version counter at the highest current version among its releasable members.
- Advances the shared counter using the highest bump kind among changed members (or a patch bump for external dependency updates).
- Rolls changed members and their direct or transitive dependents in the same rolling group to the new shared version, updating dependency requirements (including `[workspace.dependencies]`).
- Leaves untouched non-dependent members at their existing version.

See [website/docs/config.md](website/docs/config.md) for full configuration details.

## Distribution

`rolling-plz` is distributed via **crates.io**, **GHCR container images**, and the floating **`rolling`** git tag. GitHub Releases are intentionally not used.

### Crates.io

```bash
cargo install --locked rolling-plz
```

### Floating `rolling` git tag

```bash
cargo install --locked --git https://github.com/rektide/rolling-plz --tag rolling rolling-plz
```

### Container image (GHCR)

Multi-platform container images (`linux/amd64`, `linux/arm64`) are published to GHCR with OCI owner/vendor `superbfowle.at`:

```bash
docker pull ghcr.io/rektide/rolling-plz:rolling
docker run --rm -v "$PWD:/app" -w /app ghcr.io/rektide/rolling-plz:rolling update
```

## Configuration

`rolling-plz` checks configuration files in this order when `--config` is not passed:

1. `rolling-plz.toml`
2. `.rolling-plz.toml`
3. `.config/rolling-plz.toml`
4. `release-plz.toml`
5. `.release-plz.toml`
6. `.config/release-plz.toml`

Log filtering checks `ROLLING_PLZ_LOG`, then `RELEASE_PLZ_LOG`, then `RUST_LOG`.

## Fork workflow & conventions

- **Isolated feature branches:** Each fork feature lives on its own branch based directly on upstream `main@origin` (rather than stacked linearly) and is re-integrated onto `main` via merge commits as work progresses.
- **Versioning:** `rolling-plz` and `rolling_plz_core` start at `0.1.0` and generally follow upstream's major/minor/patch bumps locally when tracking upstream `main`.
- **Floating tag:** `rolling` tracks the latest rolling-plz release (both git tag and container image tag).
- **Achievement bookmarks (jj):** Named `<feature>-<subfeature?>-<YYYYMMDD>` (for example, `rolling-version-group-20261209`, `rolling-plz-brand-20261210`).
- **Publishing:** See [PUBLISHING.md](PUBLISHING.md) for the crates.io and container release procedure.

## Credits & Upstream

`rolling-plz` is a fork of [release-plz](https://github.com/release-plz/release-plz) by Marco Ieni and contributors.
See the upstream [release-plz documentation](https://release-plz.dev/) for general usage, CLI reference, and GitHub Actions guides.

<br>

<sup>
Licensed under either of <a href="LICENSE-APACHE">Apache License, Version 2.0</a>
or <a href="LICENSE-MIT">MIT license</a> at your option.
</sup>

<br>

<sub>
Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
</sub>
