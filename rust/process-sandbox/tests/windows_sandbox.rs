#![cfg(windows)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use process_sandbox::{Command, Limits, ObservedLimits, Outcome, Sandbox, Verdict};

const MIB: u64 = 1 << 20;

fn fixture() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("examples").join("sandbox_fixture.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!("missing sandbox_fixture.exe above {exe:?}: run plain `cargo test` so examples are built")
        })
}

fn cli(memory: u64, timeout_ms: u64, max_output: u64, args: &[&str]) -> StdCommand {
    let mut command = StdCommand::new(env!("CARGO_BIN_EXE_process-sandbox"));
    command
        .args([
            "--memory-bytes",
            &memory.to_string(),
            "--timeout-ms",
            &timeout_ms.to_string(),
        ])
        .args(["--max-output-bytes", &max_output.to_string(), "--"])
        .arg(fixture())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

fn run(mut command: StdCommand, input: &[u8]) -> (i32, Vec<u8>) {
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    let code = wait_bounded(&mut child, Duration::from_secs(30));
    writer.join().unwrap();
    (code, out)
}

fn wait_bounded(child: &mut Child, limit: Duration) -> i32 {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap();
        }
        assert!(
            start.elapsed() < limit,
            "process did not exit within {limit:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn library(args: &[&str], memory: u64) -> (Outcome, String, ObservedLimits) {
    let mut command = Command::new(fixture());
    command.args(args);
    let limits = Limits {
        memory_bytes: memory,
        timeout: Duration::from_secs(20),
        max_output_bytes: MIB,
    };
    let sandbox = Sandbox::spawn(&command, &limits).unwrap();
    let observed = sandbox.observed_limits();
    let mut out = Vec::new();
    let outcome = sandbox.supervise(std::io::empty(), &mut out).unwrap();
    (outcome, String::from_utf8(out).unwrap(), observed)
}

mod os {
    #![allow(unsafe_code)]
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    pub fn watch(pid: u32) -> OwnedHandle {
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "plain call; the returned handle is checked and then owned exactly once."
        )]
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null(), "could not open pid {pid}");
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "non-null handle just returned by OpenProcess with no other owner."
        )]
        unsafe {
            OwnedHandle::from_raw_handle(handle)
        }
    }

    pub fn exited_within(process: &OwnedHandle, ms: u32) -> bool {
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "the handle is live for the duration of the call."
        )]
        unsafe {
            WaitForSingleObject(process.as_raw_handle(), ms) == WAIT_OBJECT_0
        }
    }
}

fn read_pid(child: &mut Child) -> (u32, BufReader<std::process::ChildStdout>) {
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    (line.trim().parse().unwrap(), reader)
}

#[test]
fn allocating_512_mib_under_64_and_128_mib_fails_contained() {
    for (limit, chunk_mib) in [(64 * MIB, 1), (128 * MIB, 1), (64 * MIB, 512)] {
        let (outcome, out, observed) =
            library(&["alloc", "512", "3", &chunk_mib.to_string()], limit);
        assert_eq!(observed.memory_bytes, limit);
        assert!(out.contains("alloc-failed"), "{out}");
        assert!(
            outcome.peak_memory_bytes <= limit + (chunk_mib << 20) + (64 << 10),
            "peak {} > limit {limit}",
            outcome.peak_memory_bytes
        );
        assert!(outcome.violations.memory_limit_hit);
        assert_eq!(outcome.exit_code, 3);
        assert_eq!(outcome.verdict(), Verdict::LimitViolation);
    }
}

#[test]
fn exit_zero_after_a_memory_violation_is_not_reported_as_clean() {
    let (code, out) = run(cli(64 * MIB, 20_000, MIB, &["alloc", "512", "0"]), b"");
    assert!(String::from_utf8(out).unwrap().contains("alloc-failed"));
    assert_eq!(code, 6);
}

#[test]
fn a_fast_child_is_contained_before_it_runs() {
    let (outcome, out, observed) = library(&["noop"], 64 * MIB);
    let expected = ObservedLimits {
        memory_bytes: 64 * MIB,
        max_active_processes: 1,
        kill_on_close: true,
        breakaway_allowed: false,
    };
    assert_eq!(observed, expected);
    assert_eq!(outcome.total_processes, 1);
    assert_eq!((outcome.exit_code, out.as_str()), (0, ""));
    assert_eq!(outcome.verdict(), Verdict::ChildExitedZero);
}

#[test]
fn a_hanging_child_is_killed_at_the_deadline_and_its_pid_is_gone() {
    let started = Instant::now();
    let mut child = cli(64 * MIB, 500, MIB, &["pid-then-hang"]).spawn().unwrap();
    let (pid, mut rest) = read_pid(&mut child);
    let process = os::watch(pid);
    rest.read_to_end(&mut Vec::new()).unwrap();
    assert_eq!(wait_bounded(&mut child, Duration::from_secs(10)), 4);
    assert!(
        os::exited_within(&process, 0),
        "child still alive after CLI returned"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn killing_the_cli_kills_the_child() {
    let mut child = cli(64 * MIB, 60_000, MIB, &["pid-then-hang"])
        .spawn()
        .unwrap();
    let (pid, _rest) = read_pid(&mut child);
    let process = os::watch(pid);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        os::exited_within(&process, 5_000),
        "job close did not kill the child"
    );
}

#[test]
fn stdout_flood_stops_at_the_cap() {
    let (code, out) = run(cli(64 * MIB, 20_000, MIB, &["flood-stdout"]), b"");
    assert_eq!(code, 5);
    assert!(out.len() as u64 <= MIB, "{} bytes forwarded", out.len());
}

#[test]
fn stderr_flood_does_not_block_the_child() {
    let (code, out) = run(cli(64 * MIB, 20_000, MIB, &["flood-stderr", "64"]), b"");
    assert_eq!((code, out.as_slice()), (0, b"done\n".as_slice()));
}

#[test]
fn spawning_a_grandchild_is_refused() {
    let (code, out) = run(cli(64 * MIB, 20_000, MIB, &["spawn"]), b"");
    assert_eq!(String::from_utf8(out).unwrap(), "spawn-refused\n");
    assert_eq!(code, 6);
}

#[test]
fn an_open_stdin_does_not_keep_the_cli_alive() {
    let mut child = cli(64 * MIB, 20_000, MIB, &["noop"]).spawn().unwrap();
    let _held_open = child.stdin.take();
    assert_eq!(wait_bounded(&mut child, Duration::from_secs(10)), 0);
}

#[test]
fn exit_codes_are_passed_as_facts_without_synthetic_output() {
    assert_eq!(
        run(cli(64 * MIB, 20_000, MIB, &["noop"]), b""),
        (0, Vec::new())
    );
    assert_eq!(
        run(cli(64 * MIB, 20_000, MIB, &["exit", "7"]), b""),
        (1, Vec::new())
    );
}

#[test]
fn stdin_and_stdout_round_trip_binary_bytes() {
    let input: Vec<u8> = (0..3 * MIB as usize)
        .map(|i| (i * 31 % 251) as u8)
        .collect();
    let (code, out) = run(cli(64 * MIB, 20_000, 4 * MIB, &["echo"]), &input);
    assert_eq!(code, 0);
    assert!(
        out == input,
        "echo mismatch: {} vs {} bytes",
        out.len(),
        input.len()
    );
}

#[test]
fn worker_attests_its_limits_before_any_secret_is_sent() {
    let mut child = cli(64 * MIB, 20_000, MIB, &["attest"]).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    stdin.write_all(b"H").unwrap();
    stdin.flush().unwrap();
    let mut ready = String::new();
    reader.read_line(&mut ready).unwrap();
    assert_eq!(
        ready,
        format!(
            "ready memory={} processes=1 kill_on_close=true breakaway=false\n",
            64 * MIB
        )
    );
    stdin.write_all(&[0x5a; 32]).unwrap();
    drop(stdin);
    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "secret-bytes=32\n");
    assert_eq!(wait_bounded(&mut child, Duration::from_secs(10)), 0);
}

#[test]
fn child_environment_holds_only_systemroot() {
    let mut command = cli(64 * MIB, 20_000, MIB, &["env"]);
    command
        .env("PGPASSWORD", "synthetic-not-a-secret")
        .env("PGHOST", "synthetic-host");
    let (code, out) = run(command, b"");
    let out = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(code, 0);
    assert_eq!(lines.len(), 1, "{out}");
    assert!(
        lines[0].to_ascii_uppercase().starts_with("SYSTEMROOT="),
        "{out}"
    );
}

#[test]
fn arguments_round_trip_exactly() {
    let args = [
        "a b",
        "q\"uote",
        "trail\\",
        "mid\\\"x\\\\",
        "",
        "plain",
        "tab\there",
        "ends with \\\\",
    ];
    let mut all = vec!["args"];
    all.extend(args);
    let (code, out) = run(cli(64 * MIB, 20_000, MIB, &all), b"");
    let expected: String = args.iter().map(|a| format!("{a:?}\n")).collect();
    assert_eq!((code, String::from_utf8(out).unwrap()), (0, expected));
}

#[test]
fn setup_and_usage_failures_fail_closed_with_no_output() {
    let base = [
        "--memory-bytes",
        "67108864",
        "--timeout-ms",
        "1000",
        "--max-output-bytes",
        "1024",
        "--",
    ];
    let cases: [(Vec<&str>, i32); 5] = [
        (
            [&base[..], &["C:\\definitely\\missing\\worker.exe"]].concat(),
            3,
        ),
        ([&base[..], &["sandbox_fixture.exe"]].concat(), 3),
        (vec!["--memory-bytes", "1", "--", "C:\\x.exe"], 2),
        (
            [&["--timeout-ms", "5"], &base[..], &["C:\\x.exe"]].concat(),
            2,
        ),
        (
            vec![
                "--memory-bytes",
                "0",
                "--timeout-ms",
                "1",
                "--max-output-bytes",
                "1",
                "--",
                "C:\\x.exe",
            ],
            2,
        ),
    ];
    for (args, expected) in cases {
        let mut command = StdCommand::new(env!("CARGO_BIN_EXE_process-sandbox"));
        command
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        assert_eq!(run(command, b""), (expected, Vec::new()), "{args:?}");
    }
}
