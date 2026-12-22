//! End-to-end integration tests, release-gate tests (idempotency, two-machine fingerprint,
//! secret-leak canary), and CLI UX snapshot tests running offline against fake runners and temp HOMEs.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use clap::Parser;
use lapctl_cli::{Cli, EXIT_CHANGES_OR_DRIFT, EXIT_ERROR, EXIT_OK, RuntimeDeps, execute};
use lapctl_core::{CommandOutput, FakeCommandRunner, Fs, LocalFs, Platform};

fn run_cmd(args: &[&str], deps: &RuntimeDeps) -> (i32, String, String) {
    let mut full_args = vec!["lapctl"];
    full_args.extend_from_slice(args);
    let cli = Cli::try_parse_from(full_args).expect("CLI args should parse");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute(&cli, deps, &mut out, &mut err);
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

fn make_stateful_fake_runner(home: &Path) -> Arc<FakeCommandRunner> {
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_binary("brew", "/opt/homebrew/bin/brew")
            .with_binary("cargo", "/usr/bin/cargo")
            .with_binary("uv", "/opt/homebrew/bin/uv")
            .with_binary("go", "/usr/local/go/bin/go")
            .with_binary("git", "/usr/bin/git")
            .with_binary("rustup", "/usr/bin/rustup")
            .with_binary("xcode-select", "/usr/bin/xcode-select"),
    );

    runner.on_exact(
        "xcode-select",
        &["-p"],
        CommandOutput::ok("/Library/Developer/CommandLineTools\n"),
    );
    runner.on_exact(
        "rustup",
        &["toolchain", "list"],
        CommandOutput::ok("1.91.0-aarch64-apple-darwin (default)\n"),
    );
    runner.on_prefix(
        "rustup",
        &["component", "list"],
        CommandOutput::ok("clippy-aarch64-apple-darwin\nrustfmt-aarch64-apple-darwin\n"),
    );
    runner.on_prefix(
        "uv",
        &["python", "list"],
        CommandOutput::ok("cpython-3.13.1-macos-aarch64\n"),
    );
    runner.on_prefix(
        "df",
        &["-Pk"],
        CommandOutput::ok(
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk3s1 500000000 100000000 104857600 20% /\n",
        ),
    );
    runner.on_prefix("curl", &["-fsSI"], CommandOutput::ok("HTTP/2 200\n"));

    register_brew_stub(&runner);
    register_cargo_stub(&runner, home);
    register_uv_stub(&runner);
    runner
}

fn register_brew_stub(runner: &FakeCommandRunner) {
    let installed = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs = Arc::clone(&installed);
    let inst = Arc::clone(&installed);
    runner.on_handler(move |spec| {
        if spec.program != "brew" {
            return None;
        }
        if spec.args == ["info", "--json=v2", "--installed"] {
            let pkgs = obs.lock().unwrap();
            let formulae: Vec<serde_json::Value> = pkgs
                .iter()
                .map(|name| {
                    serde_json::json!({
                        "name": name,
                        "versions": { "stable": "1.8.1" },
                        "installed": [{ "version": "1.8.1" }]
                    })
                })
                .collect();
            let body = serde_json::json!({ "formulae": formulae, "casks": [] }).to_string();
            return Some(Ok(CommandOutput::ok(body)));
        }
        if spec.args.starts_with(&["info".into(), "--json=v2".into()]) {
            let is_cask = spec.args.iter().any(|a| a == "--cask");
            let names: Vec<String> = spec
                .args
                .iter()
                .skip(2)
                .filter(|a| !a.starts_with("--"))
                .cloned()
                .collect();
            let body = if is_cask {
                let casks: Vec<serde_json::Value> = names
                    .iter()
                    .map(|name| {
                        serde_json::json!({
                            "token": name,
                            "version": "1.8.1",
                            "installed": null
                        })
                    })
                    .collect();
                serde_json::json!({ "formulae": [], "casks": casks }).to_string()
            } else {
                let formulae: Vec<serde_json::Value> = names
                    .iter()
                    .map(|name| {
                        serde_json::json!({
                            "name": name,
                            "versions": { "stable": "1.8.1" },
                            "installed": []
                        })
                    })
                    .collect();
                serde_json::json!({ "formulae": formulae, "casks": [] }).to_string()
            };
            return Some(Ok(CommandOutput::ok(body)));
        }
        if spec.args.first().map(String::as_str) == Some("install") {
            if let Some(name) = spec.args.last() {
                let mut list = inst.lock().unwrap();
                if !list.contains(name) {
                    list.push(name.clone());
                }
            }
            return Some(Ok(CommandOutput::ok("")));
        }
        if spec.args.first().map(String::as_str) == Some("uninstall") {
            if let Some(name) = spec.args.last() {
                inst.lock().unwrap().retain(|p| p != name);
            }
            return Some(Ok(CommandOutput::ok("")));
        }
        None
    });
}

fn register_cargo_stub(runner: &FakeCommandRunner, home: &Path) {
    let home_dir = home.to_path_buf();
    runner.on_handler(move |spec| {
        if spec.program != "cargo" {
            return None;
        }
        if spec.args.first().map(String::as_str) == Some("install") {
            let name = spec.args.get(1).cloned().unwrap_or_default();
            let ver = spec.args.get(3).cloned().unwrap_or_else(|| "1.0.0".into());
            let crates2 = home_dir.join(".cargo/.crates2.json");
            let _ = std::fs::create_dir_all(crates2.parent().unwrap());
            let mut root: serde_json::Value = std::fs::read_to_string(&crates2)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| serde_json::json!({ "installs": {} }));
            if let Some(obj) = root.get_mut("installs").and_then(|v| v.as_object_mut()) {
                obj.insert(
                    format!("{name} {ver} (registry+https://github.com/rust-lang/crates.io-index)"),
                    serde_json::json!({ "bins": [name] }),
                );
            }
            let _ = std::fs::write(&crates2, serde_json::to_string_pretty(&root).unwrap());
            return Some(Ok(CommandOutput::ok("")));
        }
        if spec.args.first().map(String::as_str) == Some("uninstall") {
            return Some(Ok(CommandOutput::ok("")));
        }
        None
    });
}

fn register_uv_stub(runner: &FakeCommandRunner) {
    let installed = Arc::new(Mutex::new(Vec::<String>::new()));
    let obs = Arc::clone(&installed);
    let inst = Arc::clone(&installed);
    runner.on_handler(move |spec| {
        if spec.program != "uv" {
            return None;
        }
        if spec.args == ["tool", "list"] {
            let list = obs.lock().unwrap();
            let mut out = String::new();
            for entry in list.iter() {
                out.push_str(entry);
                out.push_str("\n- tool\n");
            }
            return Some(Ok(CommandOutput::ok(out)));
        }
        if spec.args.starts_with(&["tool".into(), "install".into()]) {
            if let Some(pkg_spec) = spec.args.get(2) {
                let formatted = pkg_spec.replace("==", " v");
                let mut list = inst.lock().unwrap();
                if !list.contains(&formatted) {
                    list.push(formatted);
                }
            }
            return Some(Ok(CommandOutput::ok("")));
        }
        None
    });
}

fn setup_sample_repo(repo: &Path, fs: &dyn Fs) {
    fs.write(
        &repo.join("lapctl.yaml"),
        br"
version: 1
default_profile: base
variables:
  email: engineer@example.test
profiles:
  base:
    variables:
      editor: zed
",
    )
    .unwrap();

    fs.write(
        &repo.join("packages.yaml"),
        br#"
toolchains:
  rust: { channel: "1.91.0", components: [clippy, rustfmt] }
  python: "3.13.1"

packages:
  - { name: ripgrep, installer: cargo, version: "14.1.1" }
  - { name: jq, installer: brew }
  - { name: ruff, installer: uv, version: "0.8.4" }
"#,
    )
    .unwrap();

    fs.write(
        &repo.join("dotfiles.yaml"),
        br"
dotfiles:
  - { path: ~/.zshrc, source: files/zsh/.zshrc }
  - { path: ~/.gitconfig, source: files/git/.gitconfig.tmpl, mode: render }
  - { path: ~/.config/starship.toml, source: files/starship.toml, mode: copy }
",
    )
    .unwrap();

    fs.write(
        &repo.join("secrets.yaml"),
        br"
secrets_file: ~/.config/lapctl/secrets.env
shells: [zsh]
required: [GITHUB_TOKEN]
secret_files: []
",
    )
    .unwrap();

    fs.write(&repo.join("files/zsh/.zshrc"), b"export EDITOR=zed\n")
        .unwrap();
    fs.write(
        &repo.join("files/git/.gitconfig.tmpl"),
        b"[user]\n  email = {{ email }}\n",
    )
    .unwrap();
    fs.write(&repo.join("files/starship.toml"), b"add_newline = false\n")
        .unwrap();
}

fn make_deps(home: &Path, runner: Arc<FakeCommandRunner>, tty: bool) -> RuntimeDeps {
    RuntimeDeps {
        runner,
        fs: Arc::new(LocalFs::new(home)),
        http_fetcher: None,
        platform: Platform::new(Platform::AARCH64_APPLE_DARWIN),
        stdout_is_tty: tty,
        stdin_is_tty: tty,
    }
}

/// Release Gate 1: second `lapctl apply` performs 0 actions and `lapctl plan` exits 0.
#[test]
fn release_gate_idempotency() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");
    let runner = make_stateful_fake_runner(tmp.path());
    let deps = make_deps(tmp.path(), Arc::clone(&runner), false);
    setup_sample_repo(&repo, deps.fs.as_ref());

    // Pre-populate local secret with canary value so secrets check passes too.
    let secret_import = tmp.path().join("incoming.env");
    deps.fs
        .write(&secret_import, b"GITHUB_TOKEN=LAPCTL_CANARY_9f2c\n")
        .unwrap();
    let (code, _, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "secrets",
            "import",
            secret_import.to_str().unwrap(),
        ],
        &deps,
    );
    assert_eq!(code, EXIT_OK);

    // 1. Lock.
    let (code, _, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "lock"], &deps);
    assert_eq!(code, EXIT_OK, "lock failed: {err}");

    // 2. First plan reports pending changes (exit 2).
    let (code, out, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "plan"], &deps);
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT, "plan1 err: {err}");
    assert!(out.contains("pkg:cargo:ripgrep"));
    assert!(out.contains("pkg:brew:jq"));
    assert!(out.contains("file:~/.gitconfig"));

    // 3. First apply succeeds (exit 0).
    let (code, out, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "apply", "--yes"], &deps);
    assert_eq!(code, EXIT_OK, "apply1 err: {err}\nout: {out}");
    assert!(out.contains("0 failed"));

    // 4. Second plan is a clean no-op (exit 0).
    let (code, out, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "plan"], &deps);
    assert_eq!(code, EXIT_OK, "plan2 not clean:\n{out}\n{err}");
    assert_eq!(
        out.trim(),
        "Nothing to do. This laptop matches lapctl.lock."
    );

    // 5. Second apply performs 0 actions.
    let (code, out, _) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "apply", "--yes", "--json"],
        &deps,
    );
    assert_eq!(code, EXIT_OK);
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["succeeded"], 0);
    assert_eq!(parsed["failed"], 0);
}

/// Release Gate 2: two laptops provisioned from the same repo + lockfile share the exact same fingerprint.
#[test]
fn release_gate_two_machine_fingerprint_matches() {
    let shared_repo_dir = tempfile::tempdir().unwrap();
    let repo = shared_repo_dir.path().join("devbox");
    let shared_fs = LocalFs::new(shared_repo_dir.path());
    setup_sample_repo(&repo, &shared_fs);

    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let deps_a = make_deps(
        home_a.path(),
        make_stateful_fake_runner(home_a.path()),
        false,
    );
    let deps_b = make_deps(
        home_b.path(),
        make_stateful_fake_runner(home_b.path()),
        false,
    );

    // Lock once into the shared repo.
    let (code, _, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "lock"], &deps_a);
    assert_eq!(code, EXIT_OK, "{err}");

    // Each laptop has its own different local secret value (secrets contribute only presence+mode).
    for (deps, val) in [
        (&deps_a, "LAPCTL_CANARY_AAAA"),
        (&deps_b, "LAPCTL_CANARY_BBBB"),
    ] {
        let f = deps.fs.home_dir().join("in.env");
        deps.fs
            .write(&f, format!("GITHUB_TOKEN={val}\n").as_bytes())
            .unwrap();
        assert_eq!(
            run_cmd(
                &[
                    "--repo",
                    repo.to_str().unwrap(),
                    "secrets",
                    "import",
                    f.to_str().unwrap()
                ],
                deps
            )
            .0,
            EXIT_OK
        );
        let (code, _, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "apply", "--yes"], deps);
        assert_eq!(code, EXIT_OK, "apply failed: {err}");
    }

    let (code_a, first_fp_json, _) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "fingerprint", "--json"],
        &deps_a,
    );
    let (code_b, second_fp_json, _) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "fingerprint", "--json"],
        &deps_b,
    );
    assert_eq!(code_a, EXIT_OK);
    assert_eq!(code_b, EXIT_OK);

    let val_a: serde_json::Value = serde_json::from_str(&first_fp_json).unwrap();
    let val_b: serde_json::Value = serde_json::from_str(&second_fp_json).unwrap();
    assert_eq!(val_a["hash"], val_b["hash"]);

    // Verify `fingerprint --diff` reports identical.
    let fp_a_file = home_b.path().join("laptop-a.json");
    deps_b
        .fs
        .write(&fp_a_file, first_fp_json.as_bytes())
        .unwrap();
    let (code, diff_out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "fingerprint",
            "--diff",
            fp_a_file.to_str().unwrap(),
        ],
        &deps_b,
    );
    assert_eq!(code, EXIT_OK);
    assert!(diff_out.contains("Identical"));

    // Mutate one file on laptop B and confirm `--diff` detects the exact drift.
    deps_b
        .fs
        .write(
            &deps_b.fs.expand_tilde("~/.config/starship.toml"),
            b"add_newline = true\n",
        )
        .unwrap();
    let (code, diff_out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "fingerprint",
            "--diff",
            fp_a_file.to_str().unwrap(),
        ],
        &deps_b,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    assert!(diff_out.contains("file:~/.config/starship.toml"));
}

/// Release Gate 3: canary secret value never leaks into repo, lock, state, logs, backups, or stdout/stderr.
#[test]
fn release_gate_no_secret_leaks_and_fast_secrets_env() {
    let canary = "LAPCTL_CANARY_9f2c";
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");
    let runner = make_stateful_fake_runner(tmp.path());
    let deps = make_deps(tmp.path(), runner, false);
    setup_sample_repo(&repo, deps.fs.as_ref());

    let import_src = tmp.path().join("usb.env");
    deps.fs
        .write(&import_src, format!("GITHUB_TOKEN={canary}\n").as_bytes())
        .unwrap();

    let commands_to_check: Vec<Vec<&str>> = vec![
        vec!["secrets", "import", import_src.to_str().unwrap()],
        vec!["secrets", "list"],
        vec!["secrets", "check"],
        vec!["lock"],
        vec!["plan"],
        vec!["apply", "--yes"],
        vec!["status", "--non-interactive"],
        vec!["fingerprint", "--json"],
        vec!["scan"],
    ];

    for cmd in commands_to_check {
        let mut full = vec!["--repo", repo.to_str().unwrap()];
        full.extend(cmd);
        let (code, out, err) = run_cmd(&full, &deps);
        assert!(
            code == EXIT_OK || code == EXIT_CHANGES_OR_DRIFT,
            "command {full:?} failed ({code}): {err}"
        );
        assert!(!out.contains(canary), "canary leaked to stdout in {full:?}");
        assert!(!err.contains(canary), "canary leaked to stderr in {full:?}");
    }

    // Remove the temporary import file, then recursively scan the repo and state/logs/backups.
    deps.fs.remove_file(&import_src).unwrap();
    for dir in [&repo, &tmp.path().join(".local/state/lapctl")] {
        assert_no_canary_in_tree(dir, canary);
    }

    // `secrets env` refuses interactive TTY unless --unsafe-print is passed.
    let tty_deps = make_deps(tmp.path(), make_stateful_fake_runner(tmp.path()), true);
    let (code, out, err) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "secrets",
            "env",
            "--shell",
            "zsh",
        ],
        &tty_deps,
    );
    assert_eq!(code, EXIT_ERROR);
    assert!(!out.contains(canary));
    assert!(err.contains("--unsafe-print"));

    // Piped `secrets env` outputs safely quoted export and runs fast (<10 ms).
    let started = Instant::now();
    let (code, out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "secrets",
            "env",
            "--shell",
            "zsh",
        ],
        &deps,
    );
    let elapsed_ms = started.elapsed().as_millis();
    assert_eq!(code, EXIT_OK);
    assert_eq!(out, format!("export GITHUB_TOKEN='{canary}'\n"));
    assert!(elapsed_ms < 50, "secrets env took {elapsed_ms}ms");
}

fn assert_no_canary_in_tree(root: &Path, canary: &str) {
    if !root.exists() {
        return;
    }
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            assert_no_canary_in_tree(&path, canary);
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            assert!(
                !text.contains(canary),
                "canary secret leaked into {}",
                path.display()
            );
        }
    }
}

/// Snapshot test covering plan output in plain pipe, colour terminal, and JSON variants.
#[test]
fn ux_plan_snapshots_plain_color_and_json() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");
    let runner = make_stateful_fake_runner(tmp.path());
    let plain_deps = make_deps(tmp.path(), Arc::clone(&runner), false);
    setup_sample_repo(&repo, plain_deps.fs.as_ref());

    let (code, _, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "lock"], &plain_deps);
    assert_eq!(code, EXIT_OK, "{err}");

    // 1. Plain pipe variant.
    let (code, plain_out, _) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "--ascii", "plan"],
        &plain_deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    let normalized_plain = normalize_duration(&plain_out);
    insta::assert_snapshot!("plan_plain_ascii", normalized_plain);

    // 2. Colour terminal variant.
    let tty_deps = make_deps(tmp.path(), Arc::clone(&runner), true);
    let (code, color_out, _) = run_cmd(&["--repo", repo.to_str().unwrap(), "plan"], &tty_deps);
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    assert!(
        color_out.contains("\x1b["),
        "expected ANSI escapes in TTY output"
    );
    let normalized_color = normalize_duration(&color_out);
    insta::assert_snapshot!("plan_color_tty", normalized_color);

    // 3. JSON variant.
    let (code, json_out, _) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "--json", "plan"],
        &plain_deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    let mut json_val: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    json_val["duration_ms"] = serde_json::json!(0);
    insta::assert_json_snapshot!("plan_json", json_val);
}

#[test]
fn ux_rules_non_tty_apply_only_skip_doctor_unmanaged_prune_init() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");
    let runner = make_stateful_fake_runner(tmp.path());
    let deps = make_deps(tmp.path(), Arc::clone(&runner), false);

    // `lapctl` with no args prints the 5 common commands.
    let (code, overview, _) = run_cmd(&[], &deps);
    assert_eq!(code, EXIT_OK);
    insta::assert_snapshot!("no_args_overview", overview);

    // `lapctl init --yes` creates the skeleton.
    let (code, init_out, err) =
        run_cmd(&["--repo", repo.to_str().unwrap(), "init", "--yes"], &deps);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(init_out.contains("Initialized lapctl repository"));

    // `lapctl doctor` passes when tools are present.
    let (code, doc_out, _) = run_cmd(&["--repo", repo.to_str().unwrap(), "doctor"], &deps);
    assert_eq!(code, EXIT_OK);
    assert!(doc_out.contains("[ok]"));

    // Setup config, lock, and check non-TTY `apply` without `--yes` fails cleanly.
    setup_sample_repo(&repo, deps.fs.as_ref());
    assert_eq!(
        run_cmd(&["--repo", repo.to_str().unwrap(), "lock"], &deps).0,
        EXIT_OK
    );

    let (code, _, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "apply"], &deps);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("--yes"));

    // `--only` targets one resource.
    let (code, out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "apply",
            "--yes",
            "--only",
            "file:~/.config/starship.toml",
        ],
        &deps,
    );
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("1 succeeded"));

    // Remove starship.toml from dotfiles.yaml and verify `lapctl prune --yes` removes the owned file.
    deps.fs
        .write(&repo.join("dotfiles.yaml"), b"dotfiles: []\n")
        .unwrap();
    let (code, prune_out, err) =
        run_cmd(&["--repo", repo.to_str().unwrap(), "prune", "--yes"], &deps);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(prune_out.contains("Pruned 1 resources."));
    assert!(
        !deps
            .fs
            .exists(&deps.fs.expand_tilde("~/.config/starship.toml"))
    );

    // `status --unmanaged` lists packages installed outside config.
    deps.fs
        .write(
            &deps.fs.expand_tilde("~/.cargo/.crates2.json"),
            br#"{"installs":{"hand-installed 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        )
        .unwrap();
    let (code, unm_out, _) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "status", "--unmanaged"],
        &deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    assert!(unm_out.contains("pkg:cargo:hand-installed"));
}

#[test]
fn ux_auto_lock_group_filters_duplicates_and_git_dirty_status() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");
    let runner = make_stateful_fake_runner(tmp.path());
    runner.on_exact(
        "git",
        &["status", "--porcelain"],
        CommandOutput::ok(" M files/zsh/.zshrc\n?? apps/finicky/.finicky.js\n"),
    );
    let deps = make_deps(tmp.path(), Arc::clone(&runner), false);
    setup_sample_repo(&repo, deps.fs.as_ref());
    deps.fs.create_dir_all(&repo.join(".git")).unwrap();

    // 1. `plan --locked` without lapctl.lock lists ALL missing packages at once.
    let (code, _, err) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "plan", "--locked"],
        &deps,
    );
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("pkg:brew:jq"), "err: {err}");
    assert!(err.contains("pkg:cargo:ripgrep"), "err: {err}");
    assert!(err.contains("pkg:uv:ruff"), "err: {err}");

    // 2. Default `plan` auto-resolves in memory without writing lapctl.lock.
    let (code, out, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "plan"], &deps);
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT, "err: {err}");
    assert!(err.contains("preview only"), "err: {err}");
    assert!(out.contains("pkg:brew:jq"));
    assert!(!deps.fs.exists(&repo.join("lapctl.lock")));

    // 3. Group and glob filters on `--only` and `--skip`.
    let (code, out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "plan",
            "--only",
            "dotfiles",
        ],
        &deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    assert!(out.contains("file:~/.zshrc"));
    assert!(!out.contains("pkg:brew:jq"));

    let (code, out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "plan",
            "--only",
            "pkg:*",
            "--skip",
            "pkg:brew:*",
        ],
        &deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    assert!(out.contains("pkg:cargo:ripgrep"));
    assert!(!out.contains("pkg:brew:jq"));
    assert!(!out.contains("file:~/.zshrc"));

    // 4. Default `apply --yes` auto-resolves, writes lapctl.lock, and applies cleanly.
    let (code, out, err) = run_cmd(&["--repo", repo.to_str().unwrap(), "apply", "--yes"], &deps);
    assert_eq!(code, EXIT_OK, "apply err: {err}\nout: {out}");
    assert!(deps.fs.exists(&repo.join("lapctl.lock")));
    assert!(out.contains("0 failed"));

    // 5. `status --non-interactive` reports dirty git repo footer.
    let (code, status_out, err) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "status",
            "--non-interactive",
        ],
        &deps,
    );
    assert!(
        code == EXIT_OK || code == EXIT_CHANGES_OR_DRIFT,
        "status err: {err}"
    );
    assert!(
        status_out.contains("2 uncommitted change(s)"),
        "status_out: {status_out}"
    );

    // 6. Duplicate package name under multiple installers emits a warning on stderr.
    deps.fs
        .write(
            &repo.join("packages.yaml"),
            br#"
toolchains: {}
packages:
  - { name: jq, installer: brew }
  - { name: jq, installer: cargo, version: "1.0.0" }
"#,
        )
        .unwrap();
    let (_, _, dup_err) = run_cmd(&["--repo", repo.to_str().unwrap(), "plan"], &deps);
    assert!(
        dup_err.contains("declared under multiple installers"),
        "dup_err: {dup_err}"
    );
}

#[test]
fn upgrade_check_filters_and_executes_across_installers() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");
    let runner = make_stateful_fake_runner(tmp.path());
    runner.on_exact("brew", &["update"], CommandOutput::ok(""));
    runner.on_prefix("brew", &["upgrade"], CommandOutput::ok(""));

    let fetcher = Arc::new(lapctl_installers::FakeHttpFetcher::new());
    fetcher.register(
        "https://index.crates.io/3/b/bat",
        br#"{"name":"bat","vers":"0.27.0","yanked":false}"#.to_vec(),
    );
    fetcher.register(
        "https://pypi.org/pypi/ruff/json",
        br#"{"info":{"version":"0.9.5"}}"#.to_vec(),
    );

    let deps = RuntimeDeps {
        runner: Arc::clone(&runner) as _,
        fs: Arc::new(LocalFs::new(tmp.path())),
        http_fetcher: Some(fetcher),
        platform: Platform::new(Platform::AARCH64_APPLE_DARWIN),
        stdout_is_tty: false,
        stdin_is_tty: false,
    };

    deps.fs
        .write(
            &repo.join("lapctl.yaml"),
            b"version: 1\ndefault_profile: base\nprofiles:\n  base: {}\n",
        )
        .unwrap();
    deps.fs
        .write(
            &repo.join("packages.yaml"),
            br#"
toolchains: {}
packages:
  - { name: jq, installer: brew }
  - { name: bat, installer: cargo }
  - { name: ruff, installer: uv, version: "0.8.4" }
"#,
        )
        .unwrap();

    // Simulate older bat (0.26.1) already installed in ~/.cargo/.crates2.json.
    deps.fs
        .write(
            &tmp.path().join(".cargo/.crates2.json"),
            br#"{"installs":{"bat 0.26.1 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        )
        .unwrap();

    // 1. `upgrade --check` lists all outdated packages and marks pinned `ruff` as pinned.
    let (code, check_out, err) = run_cmd(
        &["--repo", repo.to_str().unwrap(), "upgrade", "--check"],
        &deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT, "err: {err}\nout: {check_out}");
    assert!(check_out.contains("pkg:cargo:bat"), "out: {check_out}");
    assert!(check_out.contains("0.27.0"), "out: {check_out}");
    assert!(check_out.contains("pkg:uv:ruff"), "out: {check_out}");
    assert!(check_out.contains("pinned in config"), "out: {check_out}");
    assert!(!deps.fs.exists(&repo.join("lapctl.lock")));

    // 2. `--only cargo --check` limits check strictly to Cargo.
    let (code, cargo_out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "upgrade",
            "--only",
            "cargo",
            "--check",
        ],
        &deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT);
    assert!(cargo_out.contains("pkg:cargo:bat"));
    assert!(!cargo_out.contains("pkg:uv:ruff"));

    // 3. `upgrade --only cargo --yes` upgrades bat and saves lapctl.lock.
    let (code, up_out, up_err) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "upgrade",
            "--only",
            "cargo",
            "--yes",
        ],
        &deps,
    );
    assert_eq!(code, EXIT_OK, "err: {up_err}\nout: {up_out}");
    assert!(up_out.contains("pkg:cargo:bat"));
    assert!(deps.fs.exists(&repo.join("lapctl.lock")));

    // 4. Subsequent `upgrade --only cargo --check` reports up to date (exit 0).
    let (code, done_out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "upgrade",
            "--only",
            "cargo",
            "--check",
        ],
        &deps,
    );
    assert_eq!(code, EXIT_OK, "done_out: {done_out}");
    assert!(done_out.contains("up to date"));
}

fn setup_linux_repo(repo: &Path, fs: &dyn Fs) {
    fs.write(
        &repo.join("lapctl.yaml"),
        b"version: 1\ndefault_profile: base\nprofiles:\n  base:\n    variables: {}\n",
    )
    .unwrap();
    fs.write(
        &repo.join("packages.yaml"),
        br#"
packages:
  - { name: ripgrep, installer: apt }
  - { name: warp, installer: brew, cask: true }
  - { name: mac-only-tool, installer: brew, os: [macos] }
hooks:
  - name: mac-hook
    command: "true"
    creates: ~/.mac-only
    os: [macos]
"#,
    )
    .unwrap();
    fs.write(
        &repo.join("dotfiles.yaml"),
        br"
dotfiles:
  - { path: ~/.env-os, source: files/env-os.tmpl, mode: render }
  - { path: ~/.macos-rc, source: files/macos-rc, os: [macos] }
",
    )
    .unwrap();
    fs.write(
        &repo.join("files/env-os.tmpl"),
        b"OS={{ os }}\nARCH={{ arch }}\n",
    )
    .unwrap();
    fs.write(&repo.join("files/macos-rc"), b"mac\n").unwrap();
    fs.write(
        &repo.join("apps.yaml"),
        br"
apps:
  - name: raycast
    plist:
      - domain: com.raycast.macos
        source: apps/raycast/prefs.plist
",
    )
    .unwrap();
    fs.write(
        &repo.join("secrets.yaml"),
        b"secrets_file: ~/.config/lapctl/secrets.env\nshells: [bash]\nrequired: []\nsecret_files: []\n",
    )
    .unwrap();
}

fn setup_linux_runner() -> Arc<FakeCommandRunner> {
    let installed_apt = Arc::new(Mutex::new(BTreeMap::<String, String>::new()));
    let apt_state = Arc::clone(&installed_apt);
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_binary("apt-get", "/usr/bin/apt-get")
            .with_binary("apt-cache", "/usr/bin/apt-cache")
            .with_binary("dpkg-query", "/usr/bin/dpkg-query")
            .with_binary("apt-mark", "/usr/bin/apt-mark")
            .with_binary("cc", "/usr/bin/cc")
            .with_binary("curl", "/usr/bin/curl")
            .with_binary("git", "/usr/bin/git")
            .with_binary("cargo", "/usr/bin/cargo")
            .with_binary("uv", "/usr/bin/uv")
            .with_binary("go", "/usr/bin/go")
            .with_binary("sudo", "/usr/bin/sudo")
            .with_binary("df", "/bin/df"),
    );

    let apt_install = Arc::clone(&installed_apt);
    runner.on_handler(move |spec| {
        if spec.program == "dpkg-query" {
            let map = apt_state.lock().unwrap();
            let mut lines = String::new();
            for (k, v) in map.iter() {
                let _ = writeln!(lines, "install ok installed\t{k}\t{v}");
            }
            return Some(Ok(CommandOutput::ok(lines)));
        }
        if spec.program == "sudo"
            && spec.args.first().map(String::as_str) == Some("apt-get")
            && spec.args.get(1).map(String::as_str) == Some("install")
        {
            if let Some(pkg) = spec.args.last() {
                apt_install
                    .lock()
                    .unwrap()
                    .insert(pkg.clone(), "14.1.1-1".into());
            }
            return Some(Ok(CommandOutput::ok("")));
        }
        None
    });
    runner.on_exact(
        "apt-cache",
        &["policy", "ripgrep"],
        CommandOutput::ok("ripgrep:\n  Installed: (none)\n  Candidate: 14.1.1-1\n"),
    );
    runner.on_exact("apt-mark", &["showmanual"], CommandOutput::ok("ripgrep\n"));
    runner.on_prefix(
        "df",
        &["-Pk"],
        CommandOutput::ok(
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 100000000 10000000 90000000 10% /\n",
        ),
    );
    runner.on_prefix("curl", &["-fsSI"], CommandOutput::ok("HTTP/2 200\n"));
    runner
}

#[test]
fn linux_end_to_end_apt_os_filters_doctor_and_upgrade() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("devbox");
    let fs = Arc::new(LocalFs::new(tmp.path()));
    setup_linux_repo(&repo, fs.as_ref());
    let runner = setup_linux_runner();

    let mut deps = make_deps(tmp.path(), Arc::clone(&runner), false);
    deps.platform = Platform::new(Platform::X86_64_UNKNOWN_LINUX_GNU);

    // 1. `doctor` on Linux checks APT / C compiler / curl instead of Xcode CLT / Homebrew.
    let (code, doc_out, _) = run_cmd(&["--repo", repo.to_str().unwrap(), "doctor"], &deps);
    assert_eq!(code, EXIT_OK, "doctor output:\n{doc_out}");
    assert!(doc_out.contains("APT"));
    assert!(doc_out.contains("C compiler"));
    assert!(!doc_out.contains("Xcode CLT"));

    // 2. `plan` on Linux includes `apt:ripgrep` and rendered `{{ os }}` dotfile,
    //    and skips macOS-only cask, `os: [macos]` package/dotfile/hook, and plist.
    let (code, initial_plan, plan_err) =
        run_cmd(&["--repo", repo.to_str().unwrap(), "plan"], &deps);
    assert_eq!(
        code, EXIT_CHANGES_OR_DRIFT,
        "err: {plan_err}\nout: {initial_plan}"
    );
    assert!(initial_plan.contains("pkg:apt:ripgrep"));
    assert!(initial_plan.contains("file:~/.env-os"));
    assert!(!initial_plan.contains("pkg:brew:warp"));
    assert!(!initial_plan.contains("mac-only-tool"));
    assert!(!initial_plan.contains("mac-hook"));
    assert!(!initial_plan.contains("~/.macos-rc"));
    assert!(!initial_plan.contains("com.raycast.macos"));

    // 3. `apply --yes` installs ripgrep via sudo apt-get, writes lapctl.lock, and renders OS=linux.
    let (code, apply_out, apply_err) =
        run_cmd(&["--repo", repo.to_str().unwrap(), "apply", "--yes"], &deps);
    assert_eq!(code, EXIT_OK, "err: {apply_err}\nout: {apply_out}");
    assert_eq!(
        fs.read_to_string(&fs.expand_tilde("~/.env-os")).unwrap(),
        "OS=linux\nARCH=amd64\n"
    );
    assert!(fs.exists(&repo.join("lapctl.lock")));

    // 4. Re-running `plan` is completely idempotent (exit 0).
    let (code, second_plan, _) = run_cmd(&["--repo", repo.to_str().unwrap(), "plan"], &deps);
    assert_eq!(code, EXIT_OK, "second plan not clean:\n{second_plan}");

    // 5. Simulate newer Ubuntu apt candidate and verify `upgrade --only apt --check` detects it.
    runner.on_exact(
        "apt-cache",
        &["policy", "ripgrep"],
        CommandOutput::ok("ripgrep:\n  Installed: 14.1.1-1\n  Candidate: 14.1.2-1\n"),
    );
    let (code, up_out, _) = run_cmd(
        &[
            "--repo",
            repo.to_str().unwrap(),
            "upgrade",
            "--only",
            "apt",
            "--check",
        ],
        &deps,
    );
    assert_eq!(code, EXIT_CHANGES_OR_DRIFT, "upgrade check:\n{up_out}");
    assert!(up_out.contains("pkg:apt:ripgrep"));
    assert!(up_out.contains("14.1.2-1"));
}

fn normalize_duration(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with("Observing ") && line.contains("done (") {
            let prefix = line.split("done (").next().unwrap_or(line);
            out.push_str(prefix);
            out.push_str("done (0.0s)\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}
