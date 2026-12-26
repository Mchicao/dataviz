use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

pub const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;
pub const TERMINATE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct Running {
    pub pid: u32,
    alive: Arc<AtomicBool>,
}

impl Running {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
}

#[derive(Debug)]
pub struct CompletedProcess {
    pub returncode: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub enum RunError {
    TimedOut,
    OutputLimit,
    Io(io::Error),
}

impl From<io::Error> for RunError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn argv(program: &Path, arguments: &[&str]) -> Vec<OsString> {
    let mut command = vec![program.as_os_str().to_owned()];
    command.extend(arguments.iter().map(OsString::from));
    command
}

pub async fn which(program: &str, directories: &[PathBuf]) -> Option<PathBuf> {
    let program = program.to_owned();
    let directories = directories.to_vec();
    tokio::task::spawn_blocking(move || locate(&program, &directories))
        .await
        .ok()
        .flatten()
}

fn locate(program: &str, directories: &[PathBuf]) -> Option<PathBuf> {
    let extensions = path_extensions();
    if program.contains(std::path::MAIN_SEPARATOR) || (cfg!(windows) && program.contains('/')) {
        return executable(Path::new(program), &extensions);
    }
    let mut roots = directories.to_vec();
    if cfg!(windows) {
        roots.push(PathBuf::from("."));
    }
    let default = if cfg!(windows) { "." } else { ":/bin:/usr/bin" };
    let path = std::env::var_os("PATH").unwrap_or_else(|| OsString::from(default));
    roots.extend(std::env::split_paths(&path));
    roots
        .into_iter()
        .find_map(|root| executable(&root.join(program), &extensions))
}

fn path_extensions() -> Vec<String> {
    std::env::var("PATHEXT")
        .map(|extensions| {
            extensions
                .split(';')
                .map(|extension| extension.to_ascii_uppercase())
                .collect()
        })
        .unwrap_or_else(|_| vec![String::new()])
}

fn executable(path: &Path, extensions: &[String]) -> Option<PathBuf> {
    let direct = path.to_path_buf();
    let candidates = if cfg!(windows) {
        let name = path.file_name()?.to_string_lossy().to_ascii_uppercase();
        if extensions.iter().any(|extension| name.ends_with(extension)) {
            vec![direct]
        } else {
            extensions
                .iter()
                .filter(|extension| !extension.is_empty())
                .map(|extension| PathBuf::from(format!("{}{extension}", path.display())))
                .collect()
        }
    } else {
        vec![direct]
    };
    candidates
        .into_iter()
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && (cfg!(not(unix)) || executable_mode(&metadata.permissions()))
}

#[cfg(unix)]
fn executable_mode(permissions: &std::fs::Permissions) -> bool {
    use std::os::unix::fs::PermissionsExt;
    permissions.mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable_mode(_permissions: &std::fs::Permissions) -> bool {
    true
}

#[derive(Debug)]
pub struct ChildProcess {
    child: Child,
    pid: u32,
    group: bool,
    alive: Arc<AtomicBool>,
}

impl ChildProcess {
    pub fn spawn(
        program: &Path,
        arguments: &[OsString],
        directory: Option<&Path>,
        environment: &BTreeMap<String, String>,
        inherit: bool,
        group: bool,
    ) -> io::Result<Self> {
        let mut builder = Command::new(program);
        builder
            .args(arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(directory) = directory {
            builder.current_dir(directory);
        }
        if !inherit {
            builder.env_clear();
        }
        for (key, value) in environment {
            builder.env(key, value);
        }
        if group {
            #[cfg(unix)]
            builder.process_group(0);
        }
        let child = builder.spawn()?;
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("child process has no identifier"))?;
        Ok(Self {
            child,
            pid,
            group,
            alive: Arc::new(AtomicBool::new(true)),
        })
    }

    pub fn running(&self) -> Running {
        Running {
            pid: self.pid,
            alive: self.alive.clone(),
        }
    }

    pub async fn communicate(
        &mut self,
        limit: Duration,
        max_output: usize,
    ) -> Result<CompletedProcess, RunError> {
        let mut stdout = read_bounded(self.child.stdout.take(), max_output);
        let mut stderr = read_bounded(self.child.stderr.take(), max_output);
        let collected = tokio::time::timeout(limit, async {
            let (stdout, stderr) = tokio::try_join!(joined(&mut stdout), joined(&mut stderr))?;
            let status = self.child.wait().await?;
            Ok::<_, io::Error>((status, stdout, stderr))
        })
        .await;
        match collected {
            Ok(Ok((status, stdout, stderr))) => {
                self.alive.store(false, Ordering::SeqCst);
                Ok(CompletedProcess {
                    returncode: exit_code(status),
                    stdout,
                    stderr,
                })
            }
            outcome => {
                self.stop().await;
                stdout.abort();
                stderr.abort();
                match outcome {
                    Ok(Err(error)) if error.kind() == io::ErrorKind::FileTooLarge => {
                        Err(RunError::OutputLimit)
                    }
                    Ok(Err(error)) => Err(RunError::Io(error)),
                    _ => Err(RunError::TimedOut),
                }
            }
        }
    }

    pub async fn stop(&mut self) {
        let killed = if self.alive.load(Ordering::SeqCst) {
            match self.terminate().await {
                Ok(()) => true,
                Err(_) => self.child.start_kill().is_ok(),
            }
        } else {
            true
        };
        let reaped = tokio::time::timeout(TERMINATE_TIMEOUT, self.child.wait()).await;
        if killed && matches!(reaped, Ok(Ok(_))) {
            self.alive.store(false, Ordering::SeqCst);
        }
    }

    async fn terminate(&mut self) -> io::Result<()> {
        if self.group {
            terminate_tree(self.pid).await
        } else {
            self.child.start_kill()
        }
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        if self.group && self.alive.load(Ordering::SeqCst) {
            terminate_tree_blocking(self.pid);
        }
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return -signal;
        }
    }
    1
}

fn read_bounded<R: AsyncRead + Unpin + Send + 'static>(
    reader: Option<R>,
    max_output: usize,
) -> JoinHandle<io::Result<Vec<u8>>> {
    tokio::spawn(async move {
        let mut output = Vec::new();
        let Some(reader) = reader else {
            return Ok(output);
        };
        reader
            .take(max_output as u64 + 1)
            .read_to_end(&mut output)
            .await?;
        if output.len() > max_output {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "output byte budget exceeded",
            ));
        }
        Ok(output)
    })
}

async fn joined(handle: &mut JoinHandle<io::Result<Vec<u8>>>) -> io::Result<Vec<u8>> {
    match handle.await {
        Ok(result) => result,
        Err(_) => Err(io::Error::other("output reader failed")),
    }
}

pub async fn capture(
    program: &Path,
    arguments: &[OsString],
    limit: Duration,
) -> Result<CompletedProcess, RunError> {
    let mut child = ChildProcess::spawn(program, arguments, None, &BTreeMap::new(), true, false)?;
    child.communicate(limit, OUTPUT_LIMIT).await
}

#[tokio::test]
async fn oversized_child_output_returns_an_error_without_repolling_readers() {
    let mut child = ChildProcess::spawn(
        &std::env::current_exe().unwrap(),
        &["--help".into()],
        None,
        &BTreeMap::new(),
        true,
        false,
    )
    .unwrap();
    assert!(matches!(
        child.communicate(Duration::from_secs(10), 8).await,
        Err(RunError::OutputLimit)
    ));
}

#[cfg(unix)]
pub async fn terminate_tree(pid: u32) -> io::Result<()> {
    terminate_group(pid)
}

#[cfg(unix)]
pub fn terminate_tree_blocking(pid: u32) {
    let _ = terminate_group(pid);
}

#[cfg(unix)]
fn terminate_group(pid: u32) -> io::Result<()> {
    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, kill_process_group};

    let raw = i32::try_from(pid).map_err(|_| io::Error::other("process group is out of range"))?;
    let group =
        Pid::from_raw(raw).ok_or_else(|| io::Error::other("process group is not positive"))?;
    match kill_process_group(group, Signal::KILL) {
        Ok(()) => Ok(()),
        Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(windows)]
pub async fn terminate_tree(pid: u32) -> io::Result<()> {
    let identifier = pid.to_string();
    let arguments = [
        "/PID".to_owned(),
        identifier,
        "/T".to_owned(),
        "/F".to_owned(),
    ];
    match tokio::time::timeout(
        TERMINATE_TIMEOUT,
        Command::new(taskkill()?).args(arguments).output(),
    )
    .await
    {
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(_)) => Err(io::Error::other("taskkill failed")),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "taskkill deadline exceeded",
        )),
    }
}

#[cfg(windows)]
pub fn terminate_tree_blocking(pid: u32) {
    let identifier = pid.to_string();
    let arguments = ["/PID", identifier.as_str(), "/T", "/F"];
    if let Ok(program) = taskkill() {
        let _ = std::process::Command::new(program)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(windows)]
fn taskkill() -> io::Result<PathBuf> {
    if let Some(root) = std::env::var_os("SystemRoot")
        && !root.is_empty()
    {
        let system = PathBuf::from(root).join("System32").join("taskkill.exe");
        if system.is_file() {
            return Ok(system);
        }
    }
    locate("taskkill", &[])
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "taskkill is unavailable"))
}
