---
type: Guide
title: Publishing rolling-plz
description: First publication of the two fork crates and setup for automated releases.
resource: /PUBLISHING.md
status: draft
updated: { at: 2026-12-12, by: "model:openai/gpt-6.3-astra" }
sources:
  - { resource: "opencode://ses_d96628bcaffexfey55ChLEKnwO", title: "Checked the first release jobs and documented the manual bootstrap" }
  - { resource: /.github/workflows/rolling-plz.yml, title: "Fork release workflow" }
  - { resource: /rolling-plz.toml, title: "Packages selected for release" }
  - { resource: /website/docs/github/quickstart.md, title: "GitHub permissions and Trusted Publishing" }
---

# Publishing rolling-plz

Publish **`rolling_plz_core` first, then `rolling-plz`**. The CLI depends on the
library. Both start at `0.1.0`. [The release configuration](rolling-plz.toml)
excludes the upstream helper crates. Use explicit package names with Cargo, which
doesn't read `rolling-plz.toml`.

## First publication

Work from a clean checkout of the integrated `main` revision you intend to publish.
Confirm that `rektide` points to `github.com/rektide/rolling-plz`; `origin` is upstream.
Review the [CLI](CHANGELOG.md) and [library](crates/release_plz_core/CHANGELOG.md)
notes. The initial entries are curated because the Git history includes upstream releases.

Build both archives together so Cargo can verify the CLI against the unpublished library:

```sh
cargo publish --dry-run --locked -p rolling_plz_core -p rolling-plz
```

The dry run checks packaging and compilation. The first upload of each new name
requires a crates.io credential with the `publish-new` scope. Authenticate with
`cargo login` if needed, then publish the same revision:

```sh
cargo publish --locked -p rolling_plz_core -p rolling-plz
```

Cargo publishes in dependency order. If only the library succeeds, wait for
`rolling_plz_core` to appear in the index and retry just `cargo publish --locked -p rolling-plz`.

## Enable automation

1. In **Settings → Actions → General → Workflow permissions**, enable **Allow GitHub
   Actions to create and approve pull requests**. The workflow needs this setting
   to open release PRs with `GITHUB_TOKEN`.
2. Ensure the `rolling-plz` GitHub Actions environment exists.
3. Configure a trusted publisher for **each** crate:
   [rolling_plz_core](https://crates.io/crates/rolling_plz_core/settings/new-trusted-publisher)
   and [rolling-plz](https://crates.io/crates/rolling-plz/settings/new-trusted-publisher).
   Use repository `rektide/rolling-plz`, workflow `rolling-plz.yml` and environment
   `rolling-plz` for both.

## Tag the first release

A manual Cargo upload doesn't create Git tags, and the workflow skips versions
already on crates.io. Tag the exact published revision. For `0.1.0`, with `main`
still pointing at that revision:

```sh
jj tag set -r main rolling_plz_core-v0.1.0 rolling-plz-v0.1.0
jj tag set -r main --allow-move rolling
jj git push --remote rektide --bookmark main --tag rolling_plz_core-v0.1.0 --tag rolling-plz-v0.1.0 --tag rolling
```

The [container workflow](.github/workflows/docker.yml) publishes the Linux amd64 and
arm64 image at `ghcr.io/rektide/rolling-plz:rolling` (OCI vendor `superbfowle.at`).
Set `CONTAINER_IMAGE` in repository variables to override the image path.

## Subsequent releases

On pushes to `main`, [the release workflow](.github/workflows/rolling-plz.yml)
opens or updates a release PR and checks for unpublished versions. After publishing
via Trusted Publishing, it creates version tags, advances the floating `rolling` Git
tag and publishes the `rolling` image. The fork does not create GitHub Releases.

Maintain fork features on isolated branches based on `main@origin`, then merge
them into `main`. Record milestones with `<feature>-<YYYYMMDD>` bookmarks.
When tracking upstream releases, follow the size of the upstream SemVer bump on
the fork's own version line.
