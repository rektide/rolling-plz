---
type: Guide
title: Publishing rolling-plz
description: Verify and publish the fork crates locally with Cargo, then tag the published revision.
resource: /PUBLISHING.md
status: draft
updated: { at: 2026-12-12, by: "model:openai/gpt-6.3-astra" }
sources:
  - { resource: "opencode://ses_d96628bcaffexfey55ChLEKnwO", title: "Established local Cargo publication for the fork" }
  - { resource: /rolling-plz.toml, title: "Packages selected for release" }
  - { resource: /.github/workflows/docker.yml, title: "Image tags" }
---

# Publishing rolling-plz

Publish to crates.io **locally with Cargo**. The CLI (`rolling-plz`) depends on the
library (`rolling_plz_core`), so Cargo publishes the library first. GitHub Actions
handles CI and container images only.

## Prepare the release

Work from a clean checkout of the integrated `main` revision you intend to publish.
Review the [CLI](CHANGELOG.md) and [library](crates/release_plz_core/CHANGELOG.md)
notes. Both crates start at `0.1.0`. For later releases, use `rolling-plz update`
locally to prepare changes, review the diff and commit it before packaging.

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

## Tracking upstream

Maintain fork features on isolated branches based on `main@origin`, then merge
them into `main`. Record milestones with `<feature>-<YYYYMMDD>` bookmarks.
When tracking upstream releases, follow the size of the upstream SemVer bump on
the fork's own version line.
