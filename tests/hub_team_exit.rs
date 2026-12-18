use lyra::v2::hub::{
    Hub, OWNER, Status,
    team::{Config, Team, TeamOutcome},
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn fixture(root: &Path) -> (PathBuf, Hub) {
    let repo = root.join("repo with spaces");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Lyra smoke test"],
        &["config", "user.email", "smoke@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["add", "--", "base.txt"],
        &["commit", "-qm", "base"],
    ] {
        let result = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let folder = root.join("hub");
    Hub::init(&folder, &repo, "main", None).unwrap();
    let hub = Hub::open(&folder, OWNER, None).unwrap();
    (folder, hub)
}

fn missing_worker_config(root: &Path) -> Config {
    let mut config = Config {
        allow_external: true,
        max_tasks: 1,
        timeout_secs: 1,
        ..Config::default()
    };
    config.members.truncate(1);
    let worker = &mut config.members[0];
    worker.model = "not-a-real-model".to_owned();
    worker.executable = root.join("no such worker.exe");
    config
}

#[test]
fn managed_team_cli_exits_nonzero_if_no_worker_can_launch() {
    let root = tempfile::tempdir().unwrap();
    let (folder, hub) = fixture(root.path());
    let task = hub
        .create_task("Test task", "Only a temporary fixture", &[])
        .unwrap();
    let config_file = root.path().join("team.json");
    fs::write(
        &config_file,
        serde_json::to_vec(&missing_worker_config(root.path())).unwrap(),
    )
    .unwrap();

    // An absolute path in a fresh temporary directory guarantees that neither
    // an installed provider CLI nor its credentials or network are needed.
    let mut process = Command::new(env!("CARGO_BIN_EXE_lyra-v2"))
        .args(["hub", "--hub"])
        .arg(&folder)
        .args(["team", "--config"])
        .arg(config_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while process.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = process.kill();
            let output = process.wait_with_output().unwrap();
            panic!(
                "Managed CLI did not exit: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
    let output = process.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Managed team failed: 1 worker slot(s) failed"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let final_events: Vec<Value> = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert!(final_events.iter().any(|e| {
        e["state"] == "error"
            && e["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("Cannot start configured worker")
    }));
    assert_eq!(final_events.last().unwrap()["state"], "failed");
    let retained = hub.task(task).unwrap();
    assert_eq!(retained.status, Status::Claimed);
    assert!(retained.worktree.unwrap().is_dir());
    assert!(!folder.join("team.lock").exists());
}

#[test]
fn an_idle_team_waits_for_work_and_stops_cleanly_on_request() {
    let root = tempfile::tempdir().unwrap();
    let (folder, _hub) = fixture(root.path());
    let mut team = Team::start(
        folder,
        missing_worker_config(root.path()),
        env!("CARGO_BIN_EXE_lyra-v2").into(),
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while team.events().is_empty() {
        assert!(Instant::now() < deadline, "Team didn't start");
        thread::sleep(Duration::from_millis(25));
    }
    assert!(team.running());
    team.stop();
    assert_eq!(team.join().unwrap(), TeamOutcome::Stopped);
    assert_eq!(team.events().last().unwrap().state, "stopped");
}
