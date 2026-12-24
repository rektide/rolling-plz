# update

The `release-plz update` command updates the version and the changelog of the
packages containing unreleased changes.

The command:

- Downloads the packages of the project from the cargo registry.
- Compares the local packages with the downloaded ones to determine the new commits.
- Checks for API breaking changes in libraries if
  [cargo-semver-checks](https://github.com/obi1kenobi/cargo-semver-checks)
  is installed.
  _Warning:_ `cargo-semver-checks` doesn't catch every semver violation.
- Updates the packages versions based on the messages of the new commits (based
  on [conventional commits](https://www.conventionalcommits.org/) and
  [semantic versioning](https://semver.org/)).
- Updates the packages changelogs with the messages of the new commits.
- Updates all dependencies by running `cargo update` (disabled by default).

In the following example, I run `release-plz` on the `release-plz` project itself.
`Release-plz` increases the version and the changelog of the packages with
unpublished changes.

![release-plz update](https://user-images.githubusercontent.com/11428655/160762832-54300ddb-ec9c-4538-a611-c66490c47333.gif)

To learn more, run `release-plz update --help`.

## Jujutsu (`jj`) workspaces

`release-plz update` works in both colocated and non-colocated `jj` workspaces (including secondary
workspaces created with `jj workspace add`). Commit your changes or create an empty working copy
(`jj new <revision>`) before running `update`; edits to `Cargo.toml`, `Cargo.lock`, and
`CHANGELOG.md` are written directly into `@` for review and `jj commit`. Pass `--git-remote`
(or set [`git_remote`](../config.md#the-git_remote-field)) to generate changelog links against a
fork remote other than `origin`.
