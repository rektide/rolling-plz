# rolling-plz

**A fork of [release-plz](https://github.com/release-plz/release-plz) for Rust workspaces
that ship as one project.**

A rolling group shares **one sequence of release numbers**. Each release publishes only
the crates that changed and the crates in the group that depend on them. A crate's
version tells you the last release it took part in.

## How rolling releases work

Suppose `cli` depends on `engine`, which depends on `parser`. A fourth crate, `themes`,
is independent. All four belong to the same rolling group. Each commit below touches
only the named crate. **Bold** versions are new publications.

| Change | `parser` | `engine` | `cli` | `themes` |
| --- | --- | --- | --- | --- |
| Starting versions | 1.4.0 | 1.4.0 | 1.4.0 | 1.4.0 |
| `feat(parser): parse tables` | **1.5.0** | **1.5.0** | **1.5.0** | 1.4.0 |
| `fix(themes): improve contrast` | 1.5.0 | 1.5.0 | 1.5.0 | **1.5.1** |

`themes` skips `1.5.0`. Its patch goes straight to **`1.5.1`** because the group
has already reached `1.5.0`. With independent versioning, that patch would be `1.4.1`.
With lockstep versioning, all four crates would publish on both releases.

`rolling-plz` starts from the highest current version among releasable group members
and applies the largest required SemVer bump once. If one crate needs a minor bump and
another needs a patch, both get the same minor release. The update follows direct and
transitive dependents and updates dependency requirements, including `[workspace.dependencies]`.

## Get started

Install the CLI from [crates.io](https://crates.io/crates/rolling-plz). The `rolling-plz` binary can
coexist with `release-plz`.

```sh
cargo install --locked rolling-plz
```

To opt in for the whole workspace, create `rolling-plz.toml` beside the root `Cargo.toml`:

```toml
[workspace]
rolling_version_group = "editor"
```

Give each member its own version (e.g. `version = "1.4.0"`) in `Cargo.toml`.
The manifests store the last release of each crate, so `version.workspace = true`
would prevent a crate from skipping a release. To group only some crates, set
`rolling_version_group` on their `[[package]]` entries instead. Use a different
name for each independent release sequence.

Commit your configuration, then run these commands from a clean Git checkout or
Jujutsu (`jj`) workspace:

```sh
rolling-plz update
git diff
```

`update` edits manifests, the lockfile and changelogs locally. Review and commit the
diff, then publish the affected crates with Cargo. For example, after the second
change above:

```sh
cargo publish --dry-run --locked -p themes
cargo publish --locked -p themes
```

For projects that automate releases, `rolling-plz release-pr` opens or updates a
release pull request and `rolling-plz release` publishes the prepared versions.

## Coming from release-plz

The rolling policy is opt-in. Existing `release-plz.toml` files still work.
`rolling-plz` looks for `rolling-plz.toml`, `.rolling-plz.toml` and `.config/rolling-plz.toml`
first, then the corresponding `release-plz` names. Use `--config PATH` to select a file.

- Use `rolling_version_group` for a shared sequence with selective publishing, or
  `version_group` for lockstep releases. A crate cannot use both.
- **Jujutsu (`jj`) workspaces:** works in both colocated and non-colocated `jj`
  workspaces (including secondary `jj workspace add` checkouts) without mutating
  the parent `.git` directory. Tags created with `jj tag set` are read natively,
  `release-pr` infers the base branch from a bookmark under an empty `@`, and
  `--git-remote` / `[workspace] git_remote` (plus `--base-branch` / `pr_base_branch`)
  support releasing from fork remotes other than `origin`.
- See the [rolling group configuration](https://github.com/rektide/rolling-plz/blob/main/website/docs/config.md#the-rolling_version_group-field)
  and [Jujutsu workspace guide](https://github.com/rektide/rolling-plz/blob/main/website/docs/usage/release.md#detached-head-and-jujutsu-jj)
  for rules and examples.
- The [upstream documentation](https://release-plz.dev/) covers shared features such as
  Conventional Commits, `cargo-semver-checks` and changelog templates. Use the `rolling-plz`
  binary for rolling groups.
- For verbose logs, set `ROLLING_PLZ_LOG=debug`. The CLI also accepts `RELEASE_PLZ_LOG`
  and `RUST_LOG`, in that order.

## Other ways to use rolling-plz

To install from the floating `rolling` Git tag:

```sh
cargo install --locked --git https://github.com/rektide/rolling-plz --tag rolling rolling-plz
```

For Linux on amd64 or arm64, run the `rolling` container in your workspace:

```sh
docker run --rm -v "$PWD:/app" -w /app ghcr.io/rektide/rolling-plz:rolling update
```

To plan releases from Rust, use [rolling-plz-core](https://crates.io/crates/rolling-plz-core).
Maintainers can find the release procedure in the [publishing guide](https://github.com/rektide/rolling-plz/blob/main/PUBLISHING.md).

## Credits and license

`rolling-plz` builds on [release-plz](https://github.com/release-plz/release-plz)
by Marco Ieni and contributors.

Licensed under either the [Apache License, Version 2.0](https://github.com/rektide/rolling-plz/blob/main/LICENSE-APACHE)
or the [MIT license](https://github.com/rektide/rolling-plz/blob/main/LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
