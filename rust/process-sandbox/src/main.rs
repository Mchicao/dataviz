#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use process_sandbox::{Command, Limits, Sandbox, Verdict};

const EXIT_CHILD_FAILED: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_SETUP: u8 = 3;
const EXIT_TIMEOUT: u8 = 4;
const EXIT_OUTPUT_LIMIT: u8 = 5;
const EXIT_LIMIT_VIOLATION: u8 = 6;
const EXIT_IO: u8 = 7;

fn main() -> ExitCode {
    let Some((limits, command)) = parse(env::args_os().skip(1)) else {
        return fail(EXIT_USAGE, "usage error", None);
    };
    let sandbox = match Sandbox::spawn(&command, &limits) {
        Ok(sandbox) => sandbox,
        Err(err) => return fail(EXIT_SETUP, "setup failed", Some(&err)),
    };
    let outcome = match sandbox.supervise(io::stdin(), &mut io::stdout().lock()) {
        Ok(outcome) => outcome,
        Err(err) => return fail(EXIT_IO, "supervision failed", Some(&err)),
    };
    ExitCode::from(match outcome.verdict() {
        Verdict::ChildExitedZero => 0,
        Verdict::ChildFailed => EXIT_CHILD_FAILED,
        Verdict::TimedOut => EXIT_TIMEOUT,
        Verdict::OutputLimitExceeded => EXIT_OUTPUT_LIMIT,
        Verdict::LimitViolation => EXIT_LIMIT_VIOLATION,
    })
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Option<(Limits, Command)> {
    let (mut memory, mut timeout, mut output) = (None, None, None);
    loop {
        let flag = args.next()?;
        let slot = match flag.to_str()? {
            "--" => break,
            "--memory-bytes" => &mut memory,
            "--timeout-ms" => &mut timeout,
            "--max-output-bytes" => &mut output,
            _ => return None,
        };
        let value: u64 = args.next()?.to_str()?.parse().ok().filter(|&v| v > 0)?;
        if slot.replace(value).is_some() {
            return None;
        }
    }
    let limits = Limits {
        memory_bytes: memory?,
        timeout: Duration::from_millis(timeout?),
        max_output_bytes: output?,
    };
    let mut command = Command::new(args.next()?);
    command.args(args);
    if let Some(root) = env::var_os("SYSTEMROOT") {
        command.env("SYSTEMROOT", root);
    }
    Some((limits, command))
}

fn fail(code: u8, what: &str, err: Option<&io::Error>) -> ExitCode {
    let os_error = err.and_then(io::Error::raw_os_error);
    let _ = writeln!(
        io::stderr(),
        "process-sandbox: {what} (os error {os_error:?})"
    );
    ExitCode::from(code)
}
