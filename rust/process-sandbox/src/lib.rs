use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(not(windows))]
mod unsupported;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
use unsupported as sys;
#[cfg(windows)]
use windows as sys;

pub use sys::current_job_limits;

const COPY_BUFFER_BYTES: usize = 64 * 1024;
const COPY_QUEUE_CHUNKS: usize = 4;
const KILL_GRACE: Duration = Duration::from_secs(5);
const NOTIFICATION_DRAIN: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub struct Command {
    exe: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
}

impl Command {
    pub fn new(exe: impl Into<PathBuf>) -> Self {
        Self {
            exe: exe.into(),
            args: Vec::new(),
            env: Vec::new(),
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<I: IntoIterator<Item = S>, S: AsRef<OsStr>>(&mut self, args: I) -> &mut Self {
        args.into_iter().for_each(|a| {
            self.arg(a);
        });
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub memory_bytes: u64,
    pub timeout: Duration,
    pub max_output_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservedLimits {
    pub memory_bytes: u64,
    pub max_active_processes: u32,
    pub kill_on_close: bool,
    pub breakaway_allowed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Violations {
    pub memory_limit_hit: bool,
    pub process_limit_hit: bool,
}

pub(crate) struct Spawned {
    pub child: sys::Child,
    pub stdin: File,
    pub stdout: File,
    pub observed: ObservedLimits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub exit_code: u32,
    pub timed_out: bool,
    pub output_limit_exceeded: bool,
    pub violations: Violations,
    pub output_bytes: u64,
    pub peak_memory_bytes: u64,
    pub total_processes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    TimedOut,
    OutputLimitExceeded,
    LimitViolation,
    ChildFailed,
    ChildExitedZero,
}

impl Outcome {
    pub fn verdict(&self) -> Verdict {
        if self.timed_out {
            Verdict::TimedOut
        } else if self.output_limit_exceeded {
            Verdict::OutputLimitExceeded
        } else if self.violations.memory_limit_hit
            || self.violations.process_limit_hit
            || self.total_processes != 1
        {
            Verdict::LimitViolation
        } else if self.exit_code != 0 {
            Verdict::ChildFailed
        } else {
            Verdict::ChildExitedZero
        }
    }
}

pub struct Sandbox {
    pub stdin: Option<File>,
    pub stdout: Option<File>,
    child: sys::Child,
    observed: ObservedLimits,
    deadline: Instant,
    max_output_bytes: u64,
}

impl Sandbox {
    pub fn spawn(command: &Command, limits: &Limits) -> io::Result<Self> {
        if !command.exe.is_absolute() {
            return Err(invalid("executable path must be absolute"));
        }
        if limits.memory_bytes == 0 || limits.timeout.is_zero() || limits.max_output_bytes == 0 {
            return Err(invalid("limits must be non-zero"));
        }
        let deadline_from_now = || {
            Instant::now()
                .checked_add(limits.timeout)
                .ok_or_else(|| invalid("timeout too large"))
        };
        deadline_from_now()?;
        let spawned = sys::spawn(command, limits.memory_bytes)?;
        let deadline = deadline_from_now()?;
        Ok(Self {
            stdin: Some(spawned.stdin),
            stdout: Some(spawned.stdout),
            child: spawned.child,
            observed: spawned.observed,
            deadline,
            max_output_bytes: limits.max_output_bytes,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    pub fn observed_limits(&self) -> ObservedLimits {
        self.observed
    }

    pub fn terminate(&self) -> io::Result<()> {
        self.child.terminate()
    }

    pub fn supervise<R, W>(mut self, mut input: R, output: &mut W) -> io::Result<Outcome>
    where
        R: Read + Send + 'static,
        W: Write + ?Sized,
    {
        if let Some(mut child_stdin) = self.stdin.take() {
            thread::spawn(move || {
                let _ = io::copy(&mut input, &mut child_stdin);
            });
        }
        let mut output_bytes = 0u64;
        let mut stop = None;
        if let Some(stdout) = self.stdout.take() {
            let chunks = spawn_reader(stdout);
            stop = self.forward(&chunks, output, &mut output_bytes);
        }
        if stop.is_none() && self.child.wait(self.remaining())?.is_none() {
            stop = Some(Stop::TimedOut);
        }
        let exit_code = match stop {
            None => self
                .child
                .wait(Duration::ZERO)?
                .ok_or_else(|| io::Error::other("exit code lost"))?,
            Some(Stop::Error(err)) => {
                self.kill()?;
                return Err(err);
            }
            Some(Stop::TimedOut | Stop::OutputLimit) => self.kill()?,
        };
        let (peak_memory_bytes, total_processes) = self.child.accounting()?;
        Ok(Outcome {
            exit_code,
            timed_out: matches!(stop, Some(Stop::TimedOut)),
            output_limit_exceeded: matches!(stop, Some(Stop::OutputLimit)),
            violations: self.child.violations(NOTIFICATION_DRAIN)?,
            output_bytes,
            peak_memory_bytes,
            total_processes,
        })
    }

    fn forward<W: Write + ?Sized>(
        &self,
        chunks: &Receiver<io::Result<Vec<u8>>>,
        output: &mut W,
        output_bytes: &mut u64,
    ) -> Option<Stop> {
        loop {
            match chunks.recv_timeout(self.remaining()) {
                Ok(Ok(chunk)) => {
                    let total = *output_bytes + chunk.len() as u64;
                    if total > self.max_output_bytes {
                        return Some(Stop::OutputLimit);
                    }
                    if let Err(err) = output.write_all(&chunk).and_then(|()| output.flush()) {
                        return Some(Stop::Error(err));
                    }
                    *output_bytes = total;
                }
                Ok(Err(err)) => return Some(Stop::Error(err)),
                Err(RecvTimeoutError::Timeout) => return Some(Stop::TimedOut),
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    fn kill(&self) -> io::Result<u32> {
        self.child.terminate()?;
        self.child
            .wait(KILL_GRACE)?
            .ok_or_else(|| io::Error::other("sandboxed process survived termination"))
    }

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

enum Stop {
    TimedOut,
    OutputLimit,
    Error(io::Error),
}

fn spawn_reader(mut stdout: File) -> Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::sync_channel(COPY_QUEUE_CHUNKS);
    thread::spawn(move || {
        let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
        loop {
            let message = match stdout.read(&mut buffer) {
                Ok(0) => return,
                Ok(n) => Ok(buffer[..n].to_vec()),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => Err(err),
            };
            let failed = message.is_err();
            if tx.send(message).is_err() || failed {
                return;
            }
        }
    });
    rx
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
