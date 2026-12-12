# Contribution guidelines

Thank you for contributing to `rolling-plz`, a fork of
[release-plz](https://github.com/release-plz/release-plz).

If your contribution is not straightforward, please first discuss the change you
wish to make by creating a new issue before making the change.

## Reporting issues

Search the [rolling-plz issue tracker](https://github.com/rektide/rolling-plz/issues)
before opening a new issue. For a rolling group, include the starting versions,
the dependencies between crates, and the versions you expected after the update.

## Pull requests

Try to do one pull request per change.

## AI Policy

Read the [AI policy inherited from release-plz](https://github.com/release-plz/.github/blob/main/AI_POLICY.md).

## Developing

### Useful Commands

- Build and run release version:

  ```shell
  cargo build --release && cargo run --release
  ```

- Run Clippy:

  ```shell
  cargo clippy --all-targets --all-features --workspace
  ```

- Run all tests:

  ```shell
  cargo test --all-features --workspace
  ```

- Check to see if there are code formatting issues

  ```shell
  cargo fmt --all -- --check
  ```

- Format the code in the project

  ```shell
  cargo fmt --all
  ```

## Glossary

- publish: A crate can be published to crates.io or to a private cargo registry.
- rolling release: One version shared by the packages that participate in a
  [release of their group](README.md#how-rolling-releases-work).
- package: For our purposes, crate and package are synonyms.
  In the codebase, we prefer to use the word `package` instead of `crate`.

## Integration tests

To exercise rolling version groups locally without Docker:

```shell
cargo test --locked -p rolling-plz --test all rolling_version_group
```

We use Gitea as a Git server for our integration tests.

- Start the Gitea server with `cd tests && docker compose up`.
- See their OpenAPI documentation at `http://localhost:3000/api/swagger`.

If you don't want to run tests that need docker, you can run `cargo test --no-default-features`.
