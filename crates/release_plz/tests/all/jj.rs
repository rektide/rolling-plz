use std::process::Command;

use cargo_metadata::camino::Utf8Path;
use release_plz_core::{
    GitForge, GitHub, GitRelease, ReleaseConfig, ReleasePrRequest, ReleaseRequest, UpdateConfig,
    fs_utils::Utf8TempDir, update_request::UpdateRequest,
};
use secrecy::SecretString;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method, path, path_regex},
};

use crate::helpers::cmd::release_plz_cmd;

fn jj_is_installed() -> bool {
    Command::new("jj")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_jj(dir: &Utf8Path, args: &[&str]) -> String {
    let output = Command::new("jj")
        .current_dir(dir)
        .env("JJ_CONFIG", "/dev/null")
        .args([
            "--no-pager",
            "--color=never",
            "--config",
            "user.name=Test User",
            "--config",
            "user.email=test@example.com",
        ])
        .args(args)
        .output()
        .expect("failed to spawn jj");
    assert!(
        output.status.success(),
        "jj {args:?} failed in {dir}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("non-UTF-8 jj output")
}

fn write_single_crate(dir: &Utf8Path, name: &str, version: &str, config: &str) {
    fs_err::create_dir_all(dir.join("src")).unwrap();
    fs_err::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\ndescription = \"test\"\nlicense = \"MIT\"\n"
        ),
    )
    .unwrap();
    fs_err::write(dir.join("src/lib.rs"), "pub fn value() -> u32 { 1 }\n").unwrap();
    fs_err::write(
        dir.join("Cargo.lock"),
        format!("version = 4\n\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n"),
    )
    .unwrap();
    fs_err::write(dir.join("release-plz.toml"), config).unwrap();
}

#[test]
fn stub_git_beside_jj_is_rejected_loudly() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let parent = tmp.path().join("parent");
    let secondary = tmp.path().join("secondary");
    fs_err::create_dir_all(&parent).unwrap();

    run_jj(&parent, &["git", "init", "--colocate"]);
    write_single_crate(
        &parent,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\n",
    );
    run_jj(&parent, &["commit", "-m", "feat: initial release"]);
    run_jj(&parent, &["tag", "set", "-r", "@-", "v0.1.0"]);
    run_jj(
        &parent,
        &[
            "workspace",
            "add",
            "--no-colocate",
            "-r",
            "@-",
            secondary.as_str(),
        ],
    );

    // Create an accidental stray `.git` inside the non-colocated secondary jj workspace.
    git_cmd::Repo::init(&secondary);

    let output = release_plz_cmd(tmp.path())
        .current_dir(&secondary)
        .arg("update")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unrelated `.git`") && stderr.contains("backing Git store"),
        "expected loud stub-.git diagnostic, got:\n{stderr}"
    );
}

#[test]
fn non_colocated_secondary_jj_workspace_uses_parent_git_without_mutating_parent() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let parent = tmp.path().join("parent");
    let secondary = tmp.path().join("secondary");
    fs_err::create_dir_all(&parent).unwrap();

    run_jj(&parent, &["git", "init", "--colocate"]);
    run_jj(
        &parent,
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/upstream/demo",
        ],
    );
    write_single_crate(
        &parent,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\n",
    );
    run_jj(&parent, &["commit", "-m", "feat: initial release"]);
    run_jj(&parent, &["tag", "set", "-r", "@-", "v0.1.0"]);
    run_jj(&parent, &["bookmark", "create", "main", "-r", "@-"]);

    // Secondary workspace is non-colocated (no `.git` at all).
    run_jj(
        &parent,
        &[
            "workspace",
            "add",
            "--no-colocate",
            secondary.as_str(),
            "-r",
            "main",
        ],
    );
    assert!(!secondary.join(".git").exists());

    // Record parent state while parent stays on the older 0.1.0 commit.
    let parent_head_before = git_cmd::git_in_dir(&parent, &["rev-parse", "HEAD"]).unwrap();
    let parent_worktrees_before =
        git_cmd::git_in_dir(&parent, &["worktree", "list", "--porcelain"]).unwrap();

    // Advance only the secondary workspace and leave a floating empty `@` atop `@-`.
    fs_err::write(
        secondary.join("src/lib.rs"),
        "pub fn value() -> u32 { 2 }\n",
    )
    .unwrap();
    run_jj(&secondary, &["commit", "-m", "fix: improve value"]);
    run_jj(&secondary, &["bookmark", "set", "main", "-r", "@-"]);

    let assert = release_plz_cmd(tmp.path())
        .current_dir(&secondary)
        .arg("update")
        .assert();
    assert.success();

    let manifest = fs_err::read_to_string(secondary.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("version = \"0.1.1\""), "{manifest}");
    let changelog = fs_err::read_to_string(secondary.join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("improve value"), "{changelog}");
    assert!(
        changelog.contains("https://github.com/upstream/demo/compare/v0.1.0...v0.1.1"),
        "{changelog}"
    );

    // Parent workspace and its `.git` metadata must remain completely untouched.
    assert_eq!(
        git_cmd::git_in_dir(&parent, &["rev-parse", "HEAD"]).unwrap(),
        parent_head_before
    );
    assert_eq!(
        git_cmd::git_in_dir(&parent, &["worktree", "list", "--porcelain"]).unwrap(),
        parent_worktrees_before
    );
    let parent_manifest = fs_err::read_to_string(parent.join("Cargo.toml")).unwrap();
    assert!(
        parent_manifest.contains("version = \"0.1.0\""),
        "{parent_manifest}"
    );
    assert_eq!(
        git_cmd::git_in_dir(&parent, &["status", "--porcelain"]).unwrap(),
        ""
    );
}

#[test]
fn pure_non_colocated_jj_repo_reads_unexported_jj_tags_and_supports_fork_remote() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let repo_dir = tmp.path().join("pure-jj");
    fs_err::create_dir_all(&repo_dir).unwrap();

    run_jj(&repo_dir, &["git", "init", "--no-colocate"]);
    assert!(!repo_dir.join(".git").exists());
    run_jj(
        &repo_dir,
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/upstream/demo",
        ],
    );
    run_jj(
        &repo_dir,
        &[
            "git",
            "remote",
            "add",
            "rektide",
            "https://github.com/rektide/demo",
        ],
    );

    write_single_crate(
        &repo_dir,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\n",
    );
    run_jj(&repo_dir, &["commit", "-m", "feat: initial release"]);
    // Create tag in jj WITHOUT running `jj git export`.
    run_jj(&repo_dir, &["tag", "set", "-r", "@-", "v0.1.0"]);

    fs_err::write(
        repo_dir.join("src/lib.rs"),
        "pub fn value() -> u32 { 42 }\n",
    )
    .unwrap();
    run_jj(&repo_dir, &["commit", "-m", "feat: add answer"]);

    // Explicit `--git-remote rektide` selects the fork URL instead of `origin`.
    release_plz_cmd(tmp.path())
        .current_dir(&repo_dir)
        .args(["update", "--git-remote", "rektide"])
        .assert()
        .success();

    let manifest = fs_err::read_to_string(repo_dir.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("version = \"0.1.1\""), "{manifest}");
    let changelog = fs_err::read_to_string(repo_dir.join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("add answer"), "{changelog}");
    assert!(
        changelog.contains("https://github.com/rektide/demo/compare/v0.1.0...v0.1.1"),
        "{changelog}"
    );
}

#[test]
fn non_colocated_jj_rejects_dirty_wc_with_hint_and_allows_dirty_flag() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let repo_dir = tmp.path().join("dirty-jj");
    fs_err::create_dir_all(&repo_dir).unwrap();

    run_jj(&repo_dir, &["git", "init", "--no-colocate"]);
    write_single_crate(
        &repo_dir,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\n",
    );
    run_jj(&repo_dir, &["commit", "-m", "feat: initial release"]);
    run_jj(&repo_dir, &["tag", "set", "-r", "@-", "v0.1.0"]);

    fs_err::write(repo_dir.join("src/lib.rs"), "pub fn value() -> u32 { 2 }\n").unwrap();
    run_jj(&repo_dir, &["commit", "-m", "fix: committed change"]);

    // Leave an uncommitted edit inside `@`.
    fs_err::write(repo_dir.join("README.md"), "uncommitted notes\n").unwrap();

    let fail = release_plz_cmd(tmp.path())
        .current_dir(&repo_dir)
        .arg("update")
        .output()
        .unwrap();
    assert!(!fail.status.success());
    let stderr = String::from_utf8_lossy(&fail.stderr);
    assert!(
        stderr.contains("jj commit") || stderr.contains("jj new"),
        "expected jj dirty working-copy hint, got:\n{stderr}"
    );

    release_plz_cmd(tmp.path())
        .current_dir(&repo_dir)
        .args(["update", "--allow-dirty"])
        .assert()
        .success();

    let manifest = fs_err::read_to_string(repo_dir.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("version = \"0.1.1\""), "{manifest}");
}

#[test]
fn colocated_secondary_jj_workspace_with_relative_gitdir_updates_cleanly() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let parent = tmp.path().join("parent");
    let secondary = tmp.path().join("secondary");
    fs_err::create_dir_all(&parent).unwrap();

    run_jj(&parent, &["git", "init", "--colocate"]);
    run_jj(
        &parent,
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/example/demo",
        ],
    );
    write_single_crate(
        &parent,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\n",
    );
    run_jj(&parent, &["commit", "-m", "feat: initial release"]);
    run_jj(&parent, &["tag", "set", "-r", "@-", "v0.1.0"]);
    run_jj(&parent, &["git", "export"]);

    // Create a colocated secondary jj workspace with a relative `gitdir:` in `.git`,
    // matching `jw` / worktree-colocated layouts.
    run_jj(
        &parent,
        &[
            "workspace",
            "add",
            "--colocate",
            "-r",
            "@-",
            secondary.as_str(),
        ],
    );
    let git_file = fs_err::read_to_string(secondary.join(".git")).unwrap();
    let wt_name = Utf8Path::new(git_file.trim().strip_prefix("gitdir:").unwrap().trim())
        .file_name()
        .unwrap()
        .to_string();
    fs_err::write(
        secondary.join(".git"),
        format!("gitdir: ../parent/.git/worktrees/{wt_name}\n"),
    )
    .unwrap();

    fs_err::write(
        secondary.join("src/lib.rs"),
        "pub fn value() -> u32 { 3 }\n",
    )
    .unwrap();
    run_jj(&secondary, &["commit", "-m", "fix: relative gitdir fix"]);

    release_plz_cmd(tmp.path())
        .current_dir(&secondary)
        .arg("update")
        .assert()
        .success();

    let manifest = fs_err::read_to_string(secondary.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("version = \"0.1.1\""), "{manifest}");
}

async fn mount_release_pr_mocks(server: &MockServer, head_sha: &str) {
    // 1. List opened PRs -> none
    Mock::given(method("GET"))
        .and(path("/repos/rektide/demo/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(server)
        .await;
    // 2. Create release branch pointing at `@-`
    Mock::given(method("POST"))
        .and(path("/repos/rektide/demo/git/refs"))
        .and(body_partial_json(json!({ "sha": head_sha })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(server)
        .await;
    // 3. GraphQL commit on release branch (non-github.com base URLs hit `/api/graphql`)
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "createCommitOnBranch": {
                    "commit": { "oid": "1111111111111111111111111111111111111111" }
                }
            }
        })))
        .expect(1)
        .mount(server)
        .await;
    // 4. Open PR against inferred base branch `main`
    Mock::given(method("POST"))
        .and(path("/repos/rektide/demo/pulls"))
        .and(body_partial_json(json!({ "base": "main" })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "user": { "id": 1, "login": "bot" },
            "number": 7,
            "html_url": "https://github.com/rektide/demo/pull/7",
            "head": { "ref": "release-plz-test", "sha": "1111111111111111111111111111111111111111" },
            "title": "chore: release v0.1.1",
            "body": "release notes",
            "labels": []
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn non_colocated_jj_release_pr_infers_bookmark_atop_floating_wc_and_uses_fork_remote() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let fork_remote_dir = tmp.path().join("fork-remote.git");
    let repo_dir = tmp.path().join("ws");
    fs_err::create_dir_all(&fork_remote_dir).unwrap();
    fs_err::create_dir_all(&repo_dir).unwrap();

    git_cmd::git_in_dir(&fork_remote_dir, &["init", "--bare"]).unwrap();
    run_jj(&repo_dir, &["git", "init", "--no-colocate"]);
    run_jj(
        &repo_dir,
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/upstream/demo",
        ],
    );
    run_jj(
        &repo_dir,
        &["git", "remote", "add", "rektide", fork_remote_dir.as_str()],
    );

    write_single_crate(
        &repo_dir,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\n",
    );
    run_jj(&repo_dir, &["commit", "-m", "feat: initial release"]);
    run_jj(&repo_dir, &["tag", "set", "-r", "@-", "v0.1.0"]);
    fs_err::write(repo_dir.join("src/lib.rs"), "pub fn value() -> u32 { 9 }\n").unwrap();
    run_jj(&repo_dir, &["commit", "-m", "fix: ready for release pr"]);

    // Place both a tracked bookmark (`main`) and an untracked milestone bookmark on `@-`,
    // leaving a floating empty `@` atop them (`jj commit` leaves `@` empty with 1 parent).
    run_jj(&repo_dir, &["bookmark", "create", "main", "-r", "@-"]);
    run_jj(
        &repo_dir,
        &["bookmark", "create", "milestone-20261223", "-r", "@-"],
    );
    run_jj(
        &repo_dir,
        &["git", "push", "--remote", "rektide", "--bookmark", "main"],
    );

    let head_sha = run_jj(
        &repo_dir,
        &["log", "--no-graph", "-r", "@-", "-T", "commit_id"],
    )
    .trim()
    .to_string();

    let server = MockServer::start().await;
    mount_release_pr_mocks(&server, &head_sha).await;

    let manifest = repo_dir.join("Cargo.toml");
    let metadata = cargo_utils::get_manifest_metadata(&manifest).unwrap();
    let github = GitHub::new("rektide".into(), "demo".into(), SecretString::from("token"))
        .with_base_url(server.uri().parse().unwrap());
    let update_req = UpdateRequest::new(metadata)
        .unwrap()
        .with_default_package_config(UpdateConfig {
            git_only: Some(true),
            semver_check: false,
            ..Default::default()
        })
        .with_git_client(GitForge::Github(github));
    let pr_req = ReleasePrRequest::new(update_req);

    let pr = release_plz_core::release_pr(&pr_req)
        .await
        .unwrap()
        .expect("expected release PR to be created");
    assert_eq!(pr.base_branch, "main");
    assert_eq!(pr.number, 7);
}

#[tokio::test]
async fn non_colocated_jj_release_releases_secondary_tip_not_parent_head() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let parent = tmp.path().join("parent");
    let secondary = tmp.path().join("secondary");
    fs_err::create_dir_all(&parent).unwrap();

    run_jj(&parent, &["git", "init", "--colocate"]);
    write_single_crate(
        &parent,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\n",
    );
    run_jj(&parent, &["commit", "-m", "feat: initial"]);
    run_jj(
        &parent,
        &[
            "workspace",
            "add",
            "--no-colocate",
            "-r",
            "@-",
            secondary.as_str(),
        ],
    );

    let parent_head_before = git_cmd::git_in_dir(&parent, &["rev-parse", "HEAD"]).unwrap();

    // Advance secondary workspace to 0.2.0 and leave floating empty `@`.
    let manifest_text = fs_err::read_to_string(secondary.join("Cargo.toml"))
        .unwrap()
        .replace("0.1.0", "0.2.0");
    fs_err::write(secondary.join("Cargo.toml"), manifest_text).unwrap();
    fs_err::write(
        secondary.join("CHANGELOG.md"),
        "# Changelog\n\n## [0.2.0] - 2026-12-23\n\n### Added\n\n- secondary release\n",
    )
    .unwrap();
    run_jj(&secondary, &["commit", "-m", "chore: prepare 0.2.0"]);

    let secondary_tip = run_jj(
        &secondary,
        &["log", "--no-graph", "-r", "@-", "-T", "commit_id"],
    )
    .trim()
    .to_string();
    assert_ne!(secondary_tip, parent_head_before);

    let server = MockServer::start().await;
    // Associated PRs check on the secondary tip SHA (not parent's HEAD!).
    Mock::given(method("GET"))
        .and(path(format!(
            "/repos/rektide/demo/commits/{secondary_tip}/pulls"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    // Tag creation via GitHub API targeting secondary tip SHA.
    Mock::given(method("POST"))
        .and(path("/repos/rektide/demo/git/tags"))
        .and(body_partial_json(json!({
            "tag": "v0.2.0",
            "object": secondary_tip,
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "sha": "2222222222222222222222222222222222222222"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/repos/rektide/demo/git/refs$"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/rektide/demo/releases"))
        .and(body_partial_json(json!({ "tag_name": "v0.2.0" })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;

    let metadata = cargo_utils::get_manifest_metadata(&secondary.join("Cargo.toml")).unwrap();
    let github = GitHub::new("rektide".into(), "demo".into(), SecretString::from("token"))
        .with_base_url(server.uri().parse().unwrap());
    let req = ReleaseRequest::new(metadata)
        .with_git_release(GitRelease {
            forge: GitForge::Github(github),
        })
        .with_default_package_config(ReleaseConfig::default().with_git_only(true));

    let released = release_plz_core::release(&req)
        .await
        .unwrap()
        .expect("expected release outcome");
    let released_json = serde_json::to_value(&released).unwrap();
    assert_eq!(released_json["releases"].as_array().unwrap().len(), 1);
    assert_eq!(released_json["releases"][0]["tag"], "v0.2.0");

    // Parent HEAD must remain unchanged.
    assert_eq!(
        git_cmd::git_in_dir(&parent, &["rev-parse", "HEAD"]).unwrap(),
        parent_head_before
    );
}

#[test]
fn workspace_config_git_remote_selects_fork_remote_in_non_colocated_jj() {
    if !jj_is_installed() {
        return;
    }
    let tmp = Utf8TempDir::new().unwrap();
    let repo_dir = tmp.path().join("fork-cfg");
    fs_err::create_dir_all(&repo_dir).unwrap();

    run_jj(&repo_dir, &["git", "init", "--no-colocate"]);
    run_jj(
        &repo_dir,
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/upstream/demo",
        ],
    );
    run_jj(
        &repo_dir,
        &[
            "git",
            "remote",
            "add",
            "myfork",
            "https://github.com/rektide/demo-fork",
        ],
    );

    write_single_crate(
        &repo_dir,
        "demo",
        "0.1.0",
        "[workspace]\ngit_only = true\nsemver_check = false\ngit_remote = \"myfork\"\n",
    );
    run_jj(&repo_dir, &["commit", "-m", "feat: initial release"]);
    run_jj(&repo_dir, &["tag", "set", "-r", "@-", "v0.1.0"]);
    fs_err::write(repo_dir.join("src/lib.rs"), "pub fn value() -> u32 { 7 }\n").unwrap();
    run_jj(&repo_dir, &["commit", "-m", "fix: fork fix"]);

    release_plz_cmd(tmp.path())
        .current_dir(&repo_dir)
        .arg("update")
        .assert()
        .success();

    let changelog = fs_err::read_to_string(repo_dir.join("CHANGELOG.md")).unwrap();
    assert!(
        changelog.contains("https://github.com/rektide/demo-fork/compare/v0.1.0...v0.1.1"),
        "{changelog}"
    );
}
