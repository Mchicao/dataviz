use std::io;
use std::time::Duration;

use crate::{Command, ObservedLimits, Spawned, Violations};

pub(crate) enum Child {}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "process sandbox is implemented only for Windows",
    )
}

pub(crate) fn spawn(_: &Command, _: u64) -> io::Result<Spawned> {
    Err(unsupported())
}

pub fn current_job_limits() -> io::Result<ObservedLimits> {
    Err(unsupported())
}

impl Child {
    pub(crate) fn pid(&self) -> u32 {
        match *self {}
    }
    pub(crate) fn wait(&self, _: Duration) -> io::Result<Option<u32>> {
        match *self {}
    }
    pub(crate) fn terminate(&self) -> io::Result<()> {
        match *self {}
    }
    pub(crate) fn violations(&self, _: Duration) -> io::Result<Violations> {
        match *self {}
    }
    pub(crate) fn accounting(&self) -> io::Result<(u64, u32)> {
        match *self {}
    }
}
