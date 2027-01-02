# `rolling-plz-core`

The Rust library behind [rolling-plz](https://github.com/rektide/rolling-plz),
a fork of [release-plz](https://github.com/release-plz/release-plz) by Marco Ieni
and contributors. Use it to plan releases, update Cargo workspaces and publish crates.

In a **rolling version group**, crates share a sequence of release numbers. Only
changed crates and their dependents in the group take the new version. If a crate
skipped `1.5.0`, its next patch can go from `1.4.0` straight to `1.5.1`.
See the [worked example](https://github.com/rektide/rolling-plz#how-rolling-releases-work).

## Preview a workspace release

Add the package with `cargo add rolling-plz-core`. In Rust, import it as `rolling_plz_core`.

Use `UpdateConfig::with_rolling_version_group` (with a named group or
`rolling_plz_core::DEFAULT_ROLLING_VERSION_GROUP`) to configure rolling releases, or
`UpdateConfig::with_version_group` (with a named group or
`rolling_plz_core::DEFAULT_LOCKSTEP_VERSION_GROUP`) for lockstep releases.
`next_versions` calculates a plan without editing your checkout. This example uses
`cargo_metadata` 0.23 and `anyhow`. Call `preview` from a Tokio runtime at the workspace root.

```rust,no_run
use cargo_metadata::MetadataCommand;
use rolling_plz_core::{UpdateConfig, next_versions, update_request::UpdateRequest};

async fn preview() -> anyhow::Result<()> {
    let metadata = MetadataCommand::new().no_deps().exec()?;
    let config = UpdateConfig::default().with_rolling_version_group("editor");
    let request = UpdateRequest::new(metadata)?.with_default_package_config(config);
    let (plan, _repo) = next_versions(&request).await?;
    println!("{}", plan.summary());
    Ok(())
}
```

Each participating crate must declare its own version in `Cargo.toml`. Use
`rolling_plz_core::adopt::plan_adopt_workspace` to migrate `version.workspace = true`
to explicit per-crate versions and add caret requirements to internal normal/build
path dependencies. Use `UpdateRequest::with_package_config` to group selected crates
instead. Call `update(&request).await` to write the manifest, lockfile and changelog
changes.

## Jujutsu (`jj`) workspaces and fork remotes

`rolling-plz-core` supports both colocated and non-colocated Jujutsu (`jj`)
workspaces (including secondary `jj workspace add` checkouts backed by a parent
`.git` or `.jj/repo/store/git`) without mutating the parent Git repository.
Use `UpdateRequest::with_git_remote`, `ReleaseRequest::with_git_remote`, and
`ReleasePrRequest::with_base_branch` to target fork remotes and explicit PR base
branches programmatically.
