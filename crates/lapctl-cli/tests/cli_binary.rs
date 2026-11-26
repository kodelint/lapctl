//! Subprocess CLI binary tests using `assert_cmd` and an isolated temporary `HOME`.
//!
//! Never touches the host user's HOME or installs real packages.

use assert_cmd::Command;
use predicates::prelude::*;

fn lapctl_cmd(home: &std::path::Path) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("lapctl"));
    cmd.env("HOME", home);
    cmd.env("NO_COLOR", "1");
    cmd
}

#[test]
fn binary_init_secrets_scan_schema_completions_and_config_error() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");

    // 1. `lapctl` with no args succeeds and prints common commands.
    lapctl_cmd(tmp.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("lapctl plan"));

    // 2. `lapctl init --yes` creates repo skeleton.
    lapctl_cmd(tmp.path())
        .args(["--repo", repo.to_str().unwrap(), "init", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized lapctl repository"));

    // 3. `lapctl schema` outputs valid JSON Schema.
    let schema_out = lapctl_cmd(tmp.path())
        .arg("schema")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let schema_val: serde_json::Value = serde_json::from_slice(&schema_out).unwrap();
    assert!(schema_val.get("properties").is_some());

    // 4. `lapctl completions zsh` generates completions.
    lapctl_cmd(tmp.path())
        .args(["--repo", repo.to_str().unwrap(), "completions", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("#compdef lapctl"));

    // 5. `lapctl secrets import` + `lapctl secrets env` works safely via pipe.
    let src = tmp.path().join("import.env");
    std::fs::write(&src, "TEST_KEY: 'LAPCTL_CANARY_9f2c'\n").unwrap();
    lapctl_cmd(tmp.path())
        .args([
            "--repo",
            repo.to_str().unwrap(),
            "secrets",
            "import",
            src.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Imported 1 secrets"));

    lapctl_cmd(tmp.path())
        .args([
            "--repo",
            repo.to_str().unwrap(),
            "secrets",
            "env",
            "--shell",
            "zsh",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "export TEST_KEY='LAPCTL_CANARY_9f2c'",
        ));

    // 6. `lapctl scan` catches leaked canary in repo and exits 1.
    std::fs::write(repo.join("files/oops.txt"), "TOKEN=LAPCTL_CANARY_9f2c\n").unwrap();
    lapctl_cmd(tmp.path())
        .args(["--repo", repo.to_str().unwrap(), "scan"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("files/oops.txt"));
    std::fs::remove_file(repo.join("files/oops.txt")).unwrap();

    lapctl_cmd(tmp.path())
        .args(["--repo", repo.to_str().unwrap(), "scan"])
        .assert()
        .success();

    // 7. Config typo error prints miette caret diagnostic with "did you mean `cargo`?".
    std::fs::write(
        repo.join("packages.yaml"),
        "packages:\n  - { name: ripgrep, installer: crago, version: \"14.1.1\" }\n",
    )
    .unwrap();
    lapctl_cmd(tmp.path())
        .args(["--repo", repo.to_str().unwrap(), "plan"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("unknown installer `crago`"))
        .stderr(predicate::str::contains("did you mean `cargo`?"));
}
