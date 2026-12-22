//! Exercise the real subprocess adapter without a shell, network or external helper.
use std::io::{Read, Write};
use std::process::Command;
use std::time::{Duration, Instant};

use kb::process::{End, Limits, RecordLimits, Recorded, capture, record};
use kb::runlog::RunLog;

fn child(mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "process_fixture_child", "--nocapture"])
        .env("KB_PROCESS_FIXTURE", mode);
    command
}

#[test]
fn process_fixture_child() {
    let Ok(mode) = std::env::var("KB_PROCESS_FIXTURE") else {
        return;
    };
    match mode.as_str() {
        "echo" => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input).unwrap();
            println!("echo:{input}");
            eprintln!("synthetic diagnostic");
            std::process::exit(7);
        }
        "large" => {
            for _ in 0..64 {
                if std::io::stdout().write_all(&[b'x'; 16384]).is_err() {
                    break;
                }
            }
        }
        "noisy" => {
            for _ in 0..64 {
                if std::io::stderr().write_all(&[b'x'; 16384]).is_err() {
                    break;
                }
            }
        }
        "sleep" => std::thread::sleep(Duration::from_secs(60)),
        "steps" => {
            println!("the first step");
            std::io::stdout().flush().unwrap();
            // Told to the test, so that the deadline does not have to guess.
            std::fs::write(std::env::var_os("KB_PROCESS_STARTED").unwrap(), "").unwrap();
            std::thread::sleep(Duration::from_secs(60));
        }
        "descendant" => {
            let _child = child("sleep").spawn().unwrap();
            std::process::exit(0);
        }
        _ => panic!("unknown fixture mode"),
    }
}

fn limits() -> Limits {
    Limits {
        timeout: Duration::from_secs(5),
        stdout: 8192,
        stderr: 8192,
    }
}

#[test]
fn preserves_exit_stdout_and_stderr_with_stdin_eof() {
    let result = capture(&mut child("echo"), b"request", limits()).unwrap();
    assert_eq!(result.exit_code, 7);
    assert!(String::from_utf8_lossy(&result.stdout).contains("echo:request"));
    assert!(String::from_utf8_lossy(&result.stderr).contains("synthetic diagnostic"));
}

#[test]
fn refuses_excess_output() {
    let error = capture(&mut child("large"), b"", limits()).err().unwrap();
    assert!(error.message.contains("stdout exceeds"), "{error}");
    assert_eq!(error.details["kind"], "stdout-limit");
    let error = capture(&mut child("noisy"), b"", limits()).err().unwrap();
    assert!(error.message.contains("stderr exceeds"), "{error}");
    assert_eq!(error.details["kind"], "stderr-limit");
}

#[test]
fn terminates_at_deadline_including_inherited_output_pipes() {
    for mode in ["sleep", "descendant"] {
        let mut limits = limits();
        limits.timeout = Duration::from_millis(300);
        let error = capture(&mut child(mode), b"", limits).err().unwrap();
        assert_eq!(error.details["kind"], "timeout");
    }
}

fn recorded(command: &mut Command, timeout: Duration, cache: &std::path::Path) -> Recorded {
    let limits = RecordLimits {
        timeout,
        kept: 8192,
    };
    record(command, limits, RunLog::new(cache, "fixture")).unwrap()
}

#[test]
fn a_recorded_command_is_not_ended_by_its_output() {
    let cache = tempfile::tempdir().unwrap();
    let timeout = Duration::from_secs(60);
    for (mode, noisy) in [("large", 0), ("noisy", 1)] {
        let run = recorded(&mut child(mode), timeout, cache.path());
        assert_eq!(run.end, End::Exited(0), "{mode}");
        let stream = [&run.stdout, &run.stderr][noisy];
        let (head, tail) = stream.kept();
        assert_eq!(head.len(), 4096, "{mode}");
        assert_eq!(tail.unwrap().len(), 4096, "{mode}");
        let log = std::fs::read(run.log.path().unwrap()).unwrap();
        assert!(log.len() >= 64 * 16384, "{mode}: the log holds all of it");
        assert_eq!(run.log.problem(), None);
    }
    let run = recorded(&mut child("echo"), timeout, cache.path());
    assert_eq!(run.end, End::Exited(7));
    let (stdout, rest) = run.stdout.kept();
    assert!(rest.is_none(), "all of it was kept");
    assert!(
        String::from_utf8_lossy(&stdout).contains("echo:"),
        "stdin is empty"
    );
    let (stderr, _) = run.stderr.kept();
    assert!(String::from_utf8_lossy(&stderr).contains("synthetic diagnostic"));
}

#[test]
fn a_recorded_command_keeps_what_it_printed_before_the_deadline() {
    let cache = tempfile::tempdir().unwrap();
    let started = cache.path().join("started");
    // Starting the fixture takes longer on a loaded machine: try again with more time.
    for seconds in [1, 5, 25] {
        let mut command = child("steps");
        command.env("KB_PROCESS_STARTED", &started);
        let run = recorded(&mut command, Duration::from_secs(seconds), cache.path());
        assert_eq!(run.end, End::Deadline);
        if !started.exists() {
            continue;
        }
        let (stdout, _) = run.stdout.kept();
        assert!(String::from_utf8_lossy(&stdout).contains("the first step"));
        let log = std::fs::read_to_string(run.log.path().unwrap()).unwrap();
        assert!(log.contains("the first step"));
        return;
    }
    panic!("the fixture did not start");
}

#[test]
fn a_recorded_command_ends_with_its_own_exit() {
    let cache = tempfile::tempdir().unwrap();
    let started = Instant::now();
    // Its child holds both pipes and is left alone; it ends by itself after a minute.
    let run = recorded(
        &mut child("descendant"),
        Duration::from_secs(50),
        cache.path(),
    );
    assert_eq!(run.end, End::Exited(0));
    assert!(run.held);
    assert!(started.elapsed() < Duration::from_secs(50));
}
