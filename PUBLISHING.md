---
type: Guide
title: Publishing rolling-plz
description: Publish the initial release locally, then use GitHub Actions and crates.io Trusted Publishing.
resource: /PUBLISHING.md
status: draft
updated: { at: 2026-12-12, by: "model:openai/gpt-6.3-astra" }
sources:
  - { resource: "opencode://ses_d96628bcaffexfey55ChLEKnwO", title: "Documented initial uploads and optional GitHub release automation" }
  - { resource: /.github/workflows/rolling-plz.yml, title: "Release PR and publishing jobs" }
  - { resource: /website/docs/github/quickstart.md, title: "GitHub permissions and Trusted Publishing" }
  - { resource: /rolling-plz.toml, title: "Packages selected for release" }
  - { resource: /.github/workflows/docker.yml, title: "Image tags" }
---

# Publishing rolling-plz

Publish each new crate **locally with Cargo** before enabling Trusted Publishing.
The CLI (`rolling-plz`) depends on the library (`rolling_plz_core`), so Cargo
publishes the library first.

## Prepare the release

Work from a clean checkout of the integrated `main` revision you intend to publish.
Review the [CLI](CHANGELOG.md) and [library](crates/release_plz_core/CHANGELOG.md)
notes. Both crates start at `0.1.0`. The curated initial entries keep upstream
history out of the first release PR.

## Verify and publish

Use explicit package names. Cargo doesn't read [rolling-plz.toml](rolling-plz.toml),
so `--workspace` would include upstream helpers. For a CLI-only release, omit
`-p rolling_plz_core` from both commands.

Build both archives together so Cargo can verify the CLI against the unpublished library:

```sh
cargo publish --dry-run --locked -p rolling_plz_core -p rolling-plz
```

The dry run checks packaging and compilation. Authenticate locally with `cargo login`
if needed. The first upload of each new name requires `publish-new` permission;
subsequent versions need `publish-update`. Publish the same revision:

```sh
cargo publish --locked -p rolling_plz_core -p rolling-plz
```

Cargo publishes in dependency order. If only the library succeeds, wait for
`rolling_plz_core` to appear in the index and retry just `cargo publish --locked -p rolling-plz`.

## Tag the published revision

Cargo doesn't create Git tags. After the uploads succeed, tag each published crate
and advance `rolling`. For example, with `main` still at the `0.1.0` revision:

```sh
jj tag set -r main rolling_plz_core-v0.1.0 rolling-plz-v0.1.0
jj tag set -r main --allow-move rolling
```

The separate [container workflow](.github/workflows/docker.yml) runs when the CLI
or `rolling` tag is pushed to the fork (`rektide`, not upstream `origin`).
It publishes the Linux amd64 and arm64 image at `ghcr.io/rektide/rolling-plz:rolling`
(OCI vendor `superbfowle.at`).
Set `CONTAINER_IMAGE` in repository variables to override the image path.

## Subsequent releases via GitHub Actions

1. In **Settings → Actions → General → Workflow permissions**, enable **Allow GitHub
   Actions to create and approve pull requests**. This lets `GITHUB_TOKEN` open PRs.
2. Create the `rolling-plz` GitHub Actions environment if it doesn't exist.
3. Set up Trusted Publishing for both
   [rolling_plz_core](https://crates.io/crates/rolling_plz_core/settings/new-trusted-publisher)
   and [rolling-plz](https://crates.io/crates/rolling-plz/settings/new-trusted-publisher).
   Use repository `rektide/rolling-plz`, workflow `rolling-plz.yml` and environment
   `rolling-plz` for each.

On a push to `main`, [the release workflow](.github/workflows/rolling-plz.yml)
checks whether a release PR was merged (`release_always = false`). Only a merged
release PR triggers publication. After a successful release the workflow advances
`rolling` and builds the container directly, because tags pushed with `GITHUB_TOKEN`
do not start another workflow. The last job prepares the next release PR against
the latest published versions.

## Tracking upstream

Maintain fork features on isolated branches based on `main@origin`, then merge
them into `main`. Record milestones with `<feature>-<YYYYMMDD>` bookmarks.
When tracking upstream releases, follow the size of the upstream SemVer bump on
the fork's own version line.
