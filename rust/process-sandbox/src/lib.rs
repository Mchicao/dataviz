mod group;
#[cfg(unix)]
mod hyper_server;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod landlock;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod seccomp;

use std::path::PathBuf;

pub use group::{ProcessGroup, start};
#[cfg(unix)]
pub use hyper_server::HyperServer;

#[derive(Debug, Clone)]
pub struct Confinement {
    pub input: PathBuf,
    pub work: PathBuf,
    pub programs: Vec<PathBuf>,
    pub cpu_seconds: u64,
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::Path;

    use rustix::process::{
        DumpableBehavior, Pid, Resource, Rlimit, Signal, getpid, getppid, getrlimit,
        set_child_subreaper, set_dumpable_behavior, set_parent_process_death_signal, setrlimit,
    };

    use super::Confinement;
    use crate::{landlock, seccomp};

    const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
    const MAX_OPEN_FILES: u64 = 4096;

    fn failed(step: &str) -> impl Fn(rustix::io::Errno) -> String {
        let step = step.to_owned();
        move |error| format!("{step}: {error}")
    }

    fn lower(resource: Resource, wanted: u64) -> Result<(), String> {
        let hard = getrlimit(resource).maximum;
        let limit = hard.map_or(wanted, |hard| hard.min(wanted));
        setrlimit(
            resource,
            Rlimit {
                current: Some(limit),
                maximum: Some(limit),
            },
        )
        .map_err(failed("setrlimit"))
    }

    fn is_single_threaded() -> Result<(), String> {
        let threads = std::fs::read_dir("/proc/self/task")
            .map_err(|error| format!("/proc/self/task: {error}"))?
            .count();
        if threads == 1 {
            Ok(())
        } else {
            Err(format!("{threads} threads were already running"))
        }
    }

    pub fn protect_credentials() -> Result<(), String> {
        set_dumpable_behavior(DumpableBehavior::NotDumpable).map_err(failed("PR_SET_DUMPABLE"))?;
        set_child_subreaper(Some(getpid())).map_err(failed("PR_SET_CHILD_SUBREAPER"))
    }

    pub fn end_with_parent(parent: u32) -> Result<(), String> {
        set_parent_process_death_signal(Some(Signal::KILL)).map_err(failed("PR_SET_PDEATHSIG"))?;
        let expected = i32::try_from(parent).ok().and_then(Pid::from_raw);
        if expected.is_some() && getppid() == expected {
            Ok(())
        } else {
            Err("the parent process has ended".to_owned())
        }
    }

    pub fn confine(request: &Confinement) -> Result<(), String> {
        is_single_threaded()?;
        seccomp::close_inherited_files()?;
        std::fs::write("/proc/self/oom_score_adj", "1000")
            .map_err(|error| format!("oom_score_adj: {error}"))?;
        lower(Resource::Core, 0)?;
        lower(Resource::Cpu, request.cpu_seconds)?;
        lower(Resource::Fsize, MAX_FILE_BYTES)?;
        lower(Resource::Nofile, MAX_OPEN_FILES)?;
        seccomp::forbid_new_privileges()?;
        let own = std::env::current_exe().map_err(|error| format!("own program: {error}"))?;
        let mut programs: Vec<&Path> = vec![&own];
        programs.extend(request.programs.iter().map(|path| path.as_path()));
        landlock::restrict(&request.input, &request.work, &programs)?;
        seccomp::restrict()
    }
}

#[cfg(not(target_os = "linux"))]
mod other {
    use super::Confinement;

    pub fn protect_credentials() -> Result<(), String> {
        Ok(())
    }

    pub fn end_with_parent(_: u32) -> Result<(), String> {
        Ok(())
    }

    pub fn confine(_: &Confinement) -> Result<(), String> {
        Err("this system has no process sandbox".to_owned())
    }
}

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(not(target_os = "linux"))]
use other as system;

pub fn protect_credentials() -> Result<(), String> {
    system::protect_credentials()
}

pub fn end_with_parent(parent: u32) -> Result<(), String> {
    system::end_with_parent(parent)
}

pub fn confine(request: &Confinement) -> Result<(), String> {
    system::confine(request)
}
