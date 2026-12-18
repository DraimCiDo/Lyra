//! Native test fixture. It only reads/writes local test marker files, never launches
//! a CLI or connects to a Docker daemon. The test compiles it as a stand-alone binary.
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

fn barriers() -> PathBuf {
    env::var_os("LYRA_MANAGED_FIXTURE_BARRIERS")
        .expect("fixture barrier directory is required")
        .into()
}

fn fake_checker(args: &[String]) {
    let phase = args[0].as_str();
    fs::write(barriers().join(format!("checker-{phase}")), b"called").unwrap();
    match phase {
        "info" => println!(
            "{}",
            r#"{"OSType":"linux","MemoryLimit":true,"SwapLimit":true,"PidsLimit":true,"CpuCfsQuota":true,"CpuCfsPeriod":true,"SecurityOptions":["name=seccomp,profile=builtin"]}"#
        ),
        "image" if args.get(1).is_some_and(|arg| arg == "inspect") => {
            println!(r#"{{"os":"linux","volumes":null}}"#);
        }
        "run" => {
            assert!(args.iter().any(|arg| arg == "verify-fixture"));
            let source = args
                .windows(2)
                .find(|pair| pair[0] == "--mount")
                .and_then(|pair| pair[1].strip_prefix("type=bind,src="))
                .and_then(|arg| arg.strip_suffix(",dst=/source,readonly"))
                .map(Path::new)
                .expect("Lyra must pass a read-only candidate snapshot");
            assert_eq!(fs::read(source.join("answer.txt")).unwrap(), b"checked\n");
            assert!(!source.join("retained.txt").exists());
            println!("fixture checked exact candidate bytes");
        }
        "rm" if args.get(1).is_some_and(|arg| arg == "--force") => {}
        _ => panic!("unexpected Docker fixture command"),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|arg| matches!(arg.as_str(), "info" | "image" | "run" | "rm"))
    {
        fake_checker(&args);
        return ExitCode::SUCCESS;
    }

    let model = args
        .windows(2)
        .find(|pair| pair[0] == "--model")
        .map(|pair| pair[1].as_str())
        .expect("the adapter must pass an explicit fixture model");
    let barriers = barriers();
    let mut prompt = Vec::new();
    io::stdin().read_to_end(&mut prompt).unwrap();
    assert!(!prompt.is_empty());

    let (own, peer) = match model {
        "fixture-pass" => {
            fs::write("answer.txt", b"checked\n").unwrap();
            ("pass-ready", "fail-ready")
        }
        "fixture-fail" => {
            fs::write("retained.txt", b"review this unfinished work\n").unwrap();
            ("fail-ready", "pass-ready")
        }
        _ => panic!("unexpected fixture model"),
    };
    fs::write(barriers.join(own), b"ready").unwrap();
    let start = Instant::now();
    while !barriers.join(peer).is_file() {
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "Workers did not overlap"
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(barriers.join(format!("{own}-saw-peer")), b"yes").unwrap();

    if model == "fixture-pass" {
        println!(r#"{{"type":"turn.completed"}}"#);
        ExitCode::SUCCESS
    } else {
        ExitCode::from(7)
    }
}
