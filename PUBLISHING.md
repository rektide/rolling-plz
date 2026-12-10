# Publishing `rolling-plz`

`rolling-plz` publishes two fork crates to crates.io (`rolling_plz_core` and `rolling-plz`, starting at `0.1.0`) and multi-arch container images to GHCR (`ghcr.io/rektide/rolling-plz:rolling`, OCI owner/vendor `superbfowle.at`). GitHub Releases are intentionally disabled.

When tracking upstream `main@origin`, keep fork features isolated on their own branches off `main@origin`, re-integrate them onto `main`, and generally follow upstream major/minor/patch bumps locally on our `0.1.0` version line.

The unmodified workspace helper crates (`cargo_utils`, `git_cmd`, `next_version`, `test_logs`, `fake_package`) are **not** republished; `rolling_plz_core` and `rolling-plz` depend on their published upstream versions on crates.io, and `rolling-plz.toml` sets `release = false` at the workspace level.

## 1. Repository setup (one-time)

1. Ensure the GitHub repository exists at `rektide/rolling-plz` and update the local `fork` remote if needed:
   ```bash
   jj git remote set-url fork git@github.com:rektide/rolling-plz.git
   ```
2. (Optional) To publish container images under a different registry/owner path than `ghcr.io/<github.repository_owner>/rolling-plz`, set the repository variable `CONTAINER_IMAGE` (for example, `ghcr.io/<org>/rolling-plz`).
3. Create the `rolling-plz` GitHub Actions environment in repository settings (used by `.github/workflows/rolling-plz.yml`).

## 2. Initial crates.io publish (manual, in order)

The first publish of a new crate name on crates.io must be done manually before configuring Trusted Publishing.

1. Verify packaging end-to-end locally (both crates together, using Cargo's multi-package verification):
   ```bash
   cargo package -p rolling_plz_core -p rolling-plz --locked
   ```
2. Publish `rolling_plz_core` first (or publish both in order with Cargo workspace publish):
   ```bash
   cargo publish -p rolling_plz_core -p rolling-plz --locked
   ```
   *(Or publish individually: `cargo publish -p rolling_plz_core --locked`, wait for sparse index propagation, then `cargo publish -p rolling-plz --locked`.)*

## 3. Enable crates.io Trusted Publishing (one-time, after initial publish)

Configure GitHub Actions Trusted Publishing on crates.io for **both** crates:

- `https://crates.io/crates/rolling_plz_core/settings/new-trusted-publisher`
- `https://crates.io/crates/rolling-plz/settings/new-trusted-publisher`

Use these settings for each:
- **Repository owner:** `rektide`
- **Repository name:** `rolling-plz`
- **Workflow filename:** `rolling-plz.yml`
- **Environment name:** `rolling-plz`

## 4. Push bookmarks and floating `rolling` tag

```bash
# Push integrated main, feature branches, and achievement bookmarks
jj git push --remote fork --bookmark main --bookmark rolling-version-group --bookmark rolling-version-group-20261209 --bookmark rolling-plz-brand --bookmark rolling-plz-brand-20261210

# Push the floating rolling tag (also triggers .github/workflows/docker.yml to publish GHCR :rolling)
git push --force fork refs/tags/rolling
```

## 5. Ongoing releases

On pushes to `main` in `rektide/rolling-plz`, `.github/workflows/rolling-plz.yml`:
1. Opens/updates a release PR via `rolling-plz release-pr`.
2. When merged, publishes `rolling_plz_core` and `rolling-plz` to crates.io via Trusted Publishing, creates version tags, force-moves the floating `rolling` git tag, and builds/pushes the multi-platform GHCR `:rolling` container image.
