use git_cmd::Repo;
use rolling_plz_core::fs_utils::Utf8TempDir;

use crate::helpers::{
    assert_locked_versions,
    cmd::{cargo_cmd, release_plz_cmd},
};

#[test]
fn adopt_dry_run_and_apply_migrates_workspace_and_enables_rolling_update() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let project_dir = temp_dir.path().join("project");
    let registry_dir = temp_dir.path().join("registry");

    for dir in [&project_dir, &registry_dir] {
        fs_err::create_dir_all(dir.join("crates/core/src")).unwrap();
        fs_err::create_dir_all(dir.join("crates/cli/src")).unwrap();
        fs_err::create_dir_all(dir.join("crates/docs/src")).unwrap();
        fs_err::create_dir_all(dir.join("crates/test_helper/src")).unwrap();

        fs_err::write(
            dir.join("Cargo.toml"),
            r#"[workspace]
members = ["crates/*"]
resolver = "3"

[workspace.package]
version = "0.2.0"
edition = "2024"

[workspace.dependencies]
core = { path = "crates/core" }
test_helper = { path = "crates/test_helper" }
"#,
        )
        .unwrap();

        fs_err::write(
            dir.join("crates/core/Cargo.toml"),
            r#"[package]
name = "core"
version.workspace = true
edition.workspace = true

[dev-dependencies]
test_helper.workspace = true
"#,
        )
        .unwrap();
        fs_err::write(dir.join("crates/core/src/lib.rs"), "// initial\n").unwrap();

        fs_err::write(
            dir.join("crates/cli/Cargo.toml"),
            r#"[package]
name = "cli"
version = { workspace = true }
edition.workspace = true

[dependencies]
core.workspace = true

[build-dependencies]
docs = { path = "../docs" }

[dev-dependencies]
test_helper = { path = "../test_helper" }
"#,
        )
        .unwrap();
        fs_err::write(dir.join("crates/cli/src/lib.rs"), "// initial\n").unwrap();

        fs_err::write(
            dir.join("crates/docs/Cargo.toml"),
            r#"[package]
name = "docs"
version.workspace = true
edition.workspace = true
"#,
        )
        .unwrap();
        fs_err::write(dir.join("crates/docs/src/lib.rs"), "// initial\n").unwrap();

        fs_err::write(
            dir.join("crates/test_helper/Cargo.toml"),
            r#"[package]
name = "test_helper"
version.workspace = true
edition.workspace = true
publish = false
"#,
        )
        .unwrap();
        fs_err::write(dir.join("crates/test_helper/src/lib.rs"), "// initial\n").unwrap();

        cargo_cmd()
            .current_dir(dir)
            .args(["generate-lockfile", "--offline"])
            .assert()
            .success();
    }

    let repo = Repo::init(&project_dir);
    for pkg in ["core", "cli", "docs"] {
        repo.tag_lightweight(&format!("{pkg}-v0.2.0")).unwrap();
    }

    // Before adoption, zero-config `rolling-plz update` rejects `version.workspace = true`
    // with an actionable hint pointing to `rolling-plz adopt` and `versioning`.
    let fail_output = release_plz_cmd(&temp_dir.path().join("target"))
        .current_dir(&project_dir)
        .args([
            "update",
            "--registry-manifest-path",
            registry_dir.join("Cargo.toml").as_str(),
        ])
        .env("CARGO_NET_OFFLINE", "true")
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(fail_output).unwrap();
    assert!(stderr.contains("version.workspace = true"), "{stderr}");
    assert!(stderr.contains("rolling-plz adopt"), "{stderr}");
    assert!(stderr.contains("versioning = \"lockstep\""), "{stderr}");

    // 1. `--dry-run` previews changes without modifying files.
    let dry_run_stdout = String::from_utf8(
        release_plz_cmd(&temp_dir.path().join("target"))
            .current_dir(&project_dir)
            .args(["adopt", "--dry-run"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        dry_run_stdout.contains("Dry run — no files were written."),
        "{dry_run_stdout}"
    );
    assert!(
        dry_run_stdout.contains("package.version: workspace = true -> \"0.2.0\""),
        "{dry_run_stdout}"
    );
    assert!(
        dry_run_stdout.contains("workspace.package.version: \"0.2.0\" -> (removed)"),
        "{dry_run_stdout}"
    );
    assert!(
        dry_run_stdout.contains("rolling-plz.toml: (absent) -> created ([workspace])"),
        "{dry_run_stdout}"
    );
    assert!(!project_dir.join("rolling-plz.toml").exists());
    assert!(
        fs_err::read_to_string(project_dir.join("crates/core/Cargo.toml"))
            .unwrap()
            .contains("version.workspace = true")
    );

    // 2. Apply `rolling-plz adopt`.
    let apply_stdout = String::from_utf8(
        release_plz_cmd(&temp_dir.path().join("target"))
            .current_dir(&project_dir)
            .arg("adopt")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        apply_stdout.contains("workspace.dependencies.core.version: (unset) -> \"0.2.0\""),
        "{apply_stdout}"
    );
    assert!(
        apply_stdout.contains("build-dependencies.docs.version: (unset) -> \"0.2.0\""),
        "{apply_stdout}"
    );
    assert!(
        apply_stdout.contains("rolling-plz.toml: (absent) -> created ([workspace])"),
        "{apply_stdout}"
    );

    let root_toml = fs_err::read_to_string(project_dir.join("Cargo.toml")).unwrap();
    assert!(
        root_toml.contains(r#"core = { path = "crates/core", version = "0.2.0" }"#),
        "{root_toml}"
    );
    // Dev-only workspace dep stays path-only.
    assert!(
        root_toml.contains(r#"test_helper = { path = "crates/test_helper" }"#),
        "{root_toml}"
    );
    assert!(!root_toml.contains("=0.2.0"), "{root_toml}");

    let cli_toml = fs_err::read_to_string(project_dir.join("crates/cli/Cargo.toml")).unwrap();
    assert!(cli_toml.contains("version = \"0.2.0\""), "{cli_toml}");
    assert!(
        cli_toml.contains(r#"docs = { path = "../docs", version = "0.2.0" }"#),
        "{cli_toml}"
    );
    // Path-only dev-dependency stays untouched.
    assert!(
        cli_toml.contains(r#"test_helper = { path = "../test_helper" }"#),
        "{cli_toml}"
    );
    assert!(!cli_toml.contains("=0.2.0"), "{cli_toml}");

    let rolling_cfg = fs_err::read_to_string(project_dir.join("rolling-plz.toml")).unwrap();
    assert!(rolling_cfg.contains("[workspace]"), "{rolling_cfg}");
    assert!(
        !rolling_cfg.contains("rolling_version_group"),
        "{rolling_cfg}"
    );

    // 3. Re-running `adopt` is a clean idempotent no-op.
    let second_stdout = String::from_utf8(
        release_plz_cmd(&temp_dir.path().join("target"))
            .current_dir(&project_dir)
            .arg("adopt")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(second_stdout.contains("unchanged"), "{second_stdout}");

    // 4. Commit the adopted workspace (syncing the registry baseline as well), then make a
    //    change ONLY to `core` and verify `rolling-plz update` runs in default rolling mode!
    fs_err::write(
        project_dir.join("rolling-plz.toml"),
        "[workspace]\nsemver_check = false\n",
    )
    .unwrap();
    repo.add_all_and_commit("chore: adopt rolling-plz").unwrap();
    // Apply the same adoption to `registry_dir` and move tags to the adopted commit so
    // `docs` has no unreleased changes relative to the registry baseline.
    release_plz_cmd(&temp_dir.path().join("target"))
        .current_dir(&registry_dir)
        .arg("adopt")
        .assert()
        .success();
    for pkg in ["core", "cli", "docs"] {
        repo.git(&["tag", "-f", &format!("{pkg}-v0.2.0")]).unwrap();
    }

    fs_err::write(project_dir.join("crates/core/src/lib.rs"), "// fix core\n").unwrap();
    repo.add_all_and_commit("fix: fix core").unwrap();

    release_plz_cmd(&temp_dir.path().join("target"))
        .current_dir(&project_dir)
        .args([
            "update",
            "--registry-manifest-path",
            registry_dir.join("Cargo.toml").as_str(),
        ])
        .env("CARGO_NET_OFFLINE", "true")
        .assert()
        .success();

    // `core` and dependent `cli` roll to 0.2.1; independent `docs` stays at 0.2.0!
    assert_locked_versions(
        &project_dir,
        &[
            ("core", "0.2.1"),
            ("cli", "0.2.1"),
            ("docs", "0.2.0"),
            ("test_helper", "0.2.0"),
        ],
    );
}

#[test]
fn adopt_git_only_creates_git_only_rolling_plz_toml_and_preserves_existing_release_plz_toml() {
    let temp_dir = Utf8TempDir::new().unwrap();
    let ws1 = temp_dir.path().join("ws_git_only");
    fs_err::create_dir_all(ws1.join("src")).unwrap();
    fs_err::write(
        ws1.join("Cargo.toml"),
        "[package]\nname = \"solo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs_err::write(ws1.join("src/lib.rs"), "").unwrap();

    let stdout = String::from_utf8(
        release_plz_cmd(&temp_dir.path().join("target"))
            .current_dir(&ws1)
            .args(["adopt", "--git-only"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(stdout.contains("git_only = true"), "{stdout}");
    let config = fs_err::read_to_string(ws1.join("rolling-plz.toml")).unwrap();
    assert_eq!(config, "[workspace]\ngit_only = true\n");

    // When `release-plz.toml` already exists, `adopt` does not overwrite or create `rolling-plz.toml`.
    let ws2 = temp_dir.path().join("ws_existing");
    fs_err::create_dir_all(ws2.join("src")).unwrap();
    fs_err::write(
        ws2.join("Cargo.toml"),
        "[package]\nname = \"legacy\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs_err::write(ws2.join("src/lib.rs"), "").unwrap();
    fs_err::write(ws2.join("release-plz.toml"), "[workspace]\n").unwrap();

    let stdout2 = String::from_utf8(
        release_plz_cmd(&temp_dir.path().join("target"))
            .current_dir(&ws2)
            .arg("adopt")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(stdout2.contains("release-plz.toml: unchanged"), "{stdout2}");
    assert!(
        stdout2.contains("versioning = \"independent\""),
        "{stdout2}"
    );
    assert!(!ws2.join("rolling-plz.toml").exists());
}
