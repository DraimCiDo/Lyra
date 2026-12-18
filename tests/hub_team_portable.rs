use lyra::{
    executor::ExecutionRequest,
    v2::hub::{
        Hub, OWNER, Status,
        team::{Config, Member, Provider},
    },
};
use serde_json::Value;
use std::{
    env, fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn managed_team_review_keeps_a_failed_peer_worktree_on_linux_and_windows() {
    let root = tempfile::tempdir().unwrap();
    let fixture_dir = root.path().join("fixture binaries");
    fs::create_dir(&fixture_dir).unwrap();
    let worker = fixture_dir.join(format!("fake-provider{}", env::consts::EXE_SUFFIX));
    let docker = fixture_dir.join(format!("docker{}", env::consts::EXE_SUFFIX));
    let lyra = fixture_dir.join(format!("lyra-v2{}", env::consts::EXE_SUFFIX));
    // On Windows an inherited PATH is searched after the running executable's
    // directory and system directories. Pair the exact CLI under test with its
    // native stand-in in a fresh directory, rather than relying on PATH alone.
    fs::copy(env!("CARGO_BIN_EXE_lyra-v2"), &lyra).unwrap();
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/managed-team-worker.rs");
    // Use real native binaries on both platforms, not shell scripts or live provider tools.
    let compiler = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(compiler)
        .arg("--edition=2024")
        .arg(&source)
        .arg("-o")
        .arg(&worker)
        .current_dir(&fixture_dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{compiled:?}");
    fs::copy(&worker, &docker).unwrap();

    let repo = root.path().join("repo with spaces");
    fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Lyra smoke test"],
        &["config", "user.email", "smoke@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["config", "core.autocrlf", "false"],
    ] {
        git(&repo, args);
    }
    fs::write(repo.join("answer.txt"), b"original\n").unwrap();
    git(&repo, &["add", "--", "answer.txt"]);
    git(&repo, &["commit", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);

    let hub_path = root.path().join("hub");
    Hub::init(
        &hub_path,
        &repo,
        "main",
        Some(ExecutionRequest {
            image: format!("lyra-test-fixture.invalid/check@sha256:{}", "0".repeat(64)),
            program: "verify-fixture".into(),
            args: vec![],
            timeout_secs: 5,
            memory_mib: 256,
        }),
    )
    .unwrap();
    let hub = Hub::open(&hub_path, OWNER, None).unwrap();
    let checked_id = hub.create_task("Check my patch", "Fixture", &[]).unwrap();
    let failure_id = hub.create_task("Retain my edits", "Fixture", &[]).unwrap();
    let config_file = root.path().join("team.json");
    let barriers = root.path().join("barriers");
    fs::create_dir(&barriers).unwrap();
    let members = [
        ("passing-slot", Provider::Codex, "fixture-pass"),
        ("failing-slot", Provider::Claude, "fixture-fail"),
    ]
    .into_iter()
    .map(|(name, provider, model)| Member {
        name: name.into(),
        provider,
        executable: worker.clone(),
        model: model.into(),
        reasoning: String::new(),
    })
    .collect();
    let config = Config {
        allow_external: true,
        max_tasks: 2,
        timeout_secs: 25,
        members,
        ..Config::default()
    };
    fs::write(&config_file, serde_json::to_vec(&config).unwrap()).unwrap();

    let path = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(std::iter::once(fixture_dir.clone()).chain(env::split_paths(&path)))
        .unwrap();
    let mut process = Command::new(&lyra)
        .args(["hub", "--hub"])
        .arg(&hub_path)
        .args(["team", "--config"])
        .arg(&config_file)
        .current_dir(&fixture_dir)
        .env("LYRA_MANAGED_FIXTURE_BARRIERS", &barriers)
        .env("PATH", path)
        // Should lookup resolve a real Docker installation unexpectedly, it must
        // neither use a saved context nor see a real daemon.
        .env_remove("DOCKER_CONTEXT")
        .env("DOCKER_CONFIG", root.path().join("unused-docker-config"))
        .env("DOCKER_HOST", "tcp://127.0.0.1:1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            root.path().join("no-global-git-config"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(45);
    while process.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = process.kill();
            panic!(
                "Managed team timed out: {:?}",
                process.wait_with_output().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = process.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Receipts come only from the compiled stand-in. Check preflight lookup
    // first so a regression cannot present as an unknown daemon failure.
    assert!(
        barriers.join("checker-info").is_file(),
        "native checker was not used for capability preflight\n{stdout}\n{stderr}"
    );
    for phase in ["image", "run", "rm"] {
        assert!(
            barriers.join(format!("checker-{phase}")).is_file(),
            "native checker did not reach phase {phase}\n{stdout}\n{stderr}"
        );
    }
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stderr.contains("1 worker slot(s) failed"),
        "{stdout}\n{stderr}"
    );
    let events: Vec<Value> = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(events.last().unwrap()["state"], "failed", "{events:?}");
    assert!(barriers.join("pass-ready-saw-peer").is_file(), "{events:?}");
    assert!(barriers.join("fail-ready-saw-peer").is_file(), "{events:?}");
    assert!(
        events
            .iter()
            .any(|event| { event["task"] == checked_id && event["state"] == "review" }),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| { event["task"] == failure_id && event["state"] == "error" }),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| { event["task"] == failure_id && event["state"] == "review" }),
        "{events:?}"
    );

    let checked = hub.task(checked_id).unwrap();
    let failure = hub.task(failure_id).unwrap();
    assert_eq!(checked.status, Status::Review, "{events:?}");
    assert_eq!(failure.status, Status::Claimed, "{events:?}");
    assert!(failure.check.is_none());
    let checked_worktree = checked.worktree.unwrap();
    let failed_worktree = failure.worktree.unwrap();
    assert_ne!(checked_worktree, failed_worktree);
    assert_eq!(
        fs::read(failed_worktree.join("retained.txt")).unwrap(),
        b"review this unfinished work\n"
    );
    assert_eq!(git(&failed_worktree, &["rev-parse", "HEAD"]), base);
    let diff = hub.diff(checked_id, 4096).unwrap();
    let check = checked.check.unwrap();
    assert_eq!(check["passed"], true, "{check:?}");
    assert_eq!(check["clean"], true, "{check:?}");
    assert_eq!(check["head"], diff["commit"]);
    assert_eq!(check["source_sha256"].as_str().map(str::len), Some(64));
    assert!(
        check["output"]
            .as_str()
            .unwrap()
            .contains("fixture checked exact candidate bytes")
    );
    assert_eq!(diff["uncommitted_changes"], false);
    assert_eq!(diff["truncated"], false);
    let patch = diff["patch"].as_str().unwrap();
    assert!(patch.contains("-original\n+checked"), "{patch}");
    assert_eq!(
        git(&checked_worktree, &["rev-parse", "HEAD"]),
        diff["commit"]
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    assert_eq!(fs::read(repo.join("answer.txt")).unwrap(), b"original\n");
    assert!(!hub_path.join("team.lock").exists());
}
