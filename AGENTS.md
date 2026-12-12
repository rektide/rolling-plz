# Agent instructions

* A clean codebase is more important than maintaining retrocompatibility of the libraries in this workspace.
* Prefer writing integration tests `crates/release_plz/tests/` vs inventing new test setups in `crates/release_plz_core/`, especially if the resulting LOC would be less.
* This repository is the `rolling-plz` fork (`rektide/rolling-plz`).
  * Isolate each change vs upstream into its own feature branch based on upstream `main@origin`, rather than stacking features in one linear line; re-integrate feature branches onto `main` as we work.
  * Record major milestones with jj bookmarks named `<feature>-<subfeature?>-<YYYYMMDD>` (e.g. `rolling-version-group-20261209`, `rolling-plz-brand-20261210`).
  * `rolling` is the floating git tag (and container image tag) tracking the latest release.
  * Fork crate versions (`rolling-plz`, `rolling-plz-core`) start at `0.1.0`; when tracking upstream `main`, follow upstream major/minor/patch bumps locally.
  * Publish `rolling-plz-core` and `rolling-plz` locally with Cargo to crates.io. Distribute container images through GHCR (OCI owner/vendor `superbfowle.at`); do not add GitHub Releases.
