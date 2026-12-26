use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

const SOCKET: &str = "hyper";
const MAX_SOCKET_PATH: usize = 107;
const START_LIMIT: Duration = Duration::from_secs(60);
const STOP_LIMIT: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_millis(5);
const HANDLED_HERE: [&str; 3] = [
    "no_default_parameters",
    "callback_connection",
    "listen_connection",
];

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub struct HyperServer {
    endpoint: String,
    directory: PathBuf,
    stop: Option<Sender<Duration>>,
    owner: Option<JoinHandle<io::Result<()>>>,
}

impl HyperServer {
    pub fn start<'a>(
        hyperd: &Path,
        parameters: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, String> {
        if !hyperd.exists() {
            return Err(format!(
                "configuration error: Hyper executable not found at: {}",
                hyperd.display()
            ));
        }
        let directory = std::env::temp_dir().join(format!(
            "hyper-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let socket = directory.join(SOCKET);
        if socket.as_os_str().as_bytes().len() > MAX_SOCKET_PATH {
            return Err(format!(
                "The temporary folder path is too long for a socket: {}",
                directory.display()
            ));
        }
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|error| format!("Failed to create socket directory: {error}"))?;
        let mut server = Self {
            endpoint: format!("tab.domain://{}/domain/{SOCKET}", directory.display()),
            directory,
            stop: None,
            owner: None,
        };
        let command = command(hyperd, &server.endpoint, parameters);
        let (stop, stopped) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        server.owner = Some(
            std::thread::Builder::new()
                .name("hyperd".to_owned())
                .spawn(move || own(command, &socket, &ready, &stopped))
                .map_err(|error| error.to_string())?,
        );
        server.stop = Some(stop);
        started
            .recv()
            .map_err(|_| "the Hyper owner ended".to_owned())??;
        Ok(server)
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn shutdown(mut self, patience: Duration) -> Result<(), String> {
        self.finish(patience).map_err(|error| error.to_string())
    }

    fn finish(&mut self, patience: Duration) -> io::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(patience);
        }
        let ended = match self.owner.take() {
            Some(owner) => owner
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("the Hyper owner failed"))),
            None => Ok(()),
        };
        let _ = std::fs::remove_dir_all(&self.directory);
        ended
    }
}

impl Drop for HyperServer {
    fn drop(&mut self) {
        let _ = self.finish(STOP_LIMIT);
    }
}

fn command<'a>(
    hyperd: &Path,
    endpoint: &str,
    parameters: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Command {
    let mut command = Command::new(hyperd);
    command.args(["run", "--listen-connection", endpoint]);
    for (name, value) in parameters {
        if HANDLED_HERE.contains(&name) {
            continue;
        }
        let name = name.replace('_', "-");
        command.arg(if value.is_empty() {
            format!("--{name}")
        } else {
            format!("--{name}={value}")
        });
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    end_with_owner(&mut command);
    command
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn end_with_owner(command: &mut Command) {
    use rustix::process::{getpid, getppid, set_parent_process_death_signal};

    let parent = getpid();
    let prepare = move || -> io::Result<()> {
        set_parent_process_death_signal(Some(Signal::KILL))?;
        if getppid() == Some(parent) {
            Ok(())
        } else {
            Err(rustix::io::Errno::SRCH.into())
        }
    };
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, prepare);
    }
}

fn own(
    mut command: Command,
    socket: &Path,
    ready: &Sender<Result<(), String>>,
    stopped: &Receiver<Duration>,
) -> io::Result<()> {
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = ready.send(Err(format!("Failed to start Hyper server: {error}")));
            return Ok(());
        }
    };
    let started = wait_until_ready(&mut child, socket);
    let is_running = started.is_ok();
    if ready.send(started).is_err() || !is_running {
        let _ = child.kill();
        return child.wait().map(|_| ());
    }
    end(&mut child, stopped.recv().unwrap_or(STOP_LIMIT))
}

fn wait_until_ready(child: &mut Child, socket: &Path) -> Result<(), String> {
    let limit = Instant::now() + START_LIMIT;
    while Instant::now() < limit {
        if UnixStream::connect(socket).is_ok() {
            return Ok(());
        }
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Err(format!(
                "Hyper ended before accepting connections: {status}"
            ));
        }
        std::thread::sleep(PAUSE);
    }
    Err("Hyper did not accept connections in time".to_owned())
}

fn end(child: &mut Child, patience: Duration) -> io::Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    let _ = kill_process(Pid::from_child(child), Signal::TERM);
    let limit = Instant::now() + patience;
    while Instant::now() < limit {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        std::thread::sleep(PAUSE);
    }
    child.kill()?;
    child.wait().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_become_options_and_the_endpoint_is_a_local_socket() {
        let endpoint = "tab.domain:///work/hyper-1-0/domain/hyper";
        let settings = [
            ("no_default_parameters", ""),
            ("listen_connection", "tab.tcp://0.0.0.0:1"),
            ("skip_license", ""),
            ("date_style", "MDY"),
        ];
        let command = command(Path::new("/opt/hyperd"), endpoint, settings);
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(
            arguments,
            [
                "run",
                "--listen-connection",
                endpoint,
                "--skip-license",
                "--date-style=MDY"
            ]
        );
    }

    #[test]
    fn a_server_that_ends_early_leaves_no_folder() {
        let before = SEQUENCE.load(Ordering::Relaxed);
        let started = HyperServer::start(Path::new("/bin/false"), []);
        assert!(started.unwrap_err().contains("ended before"));
        let folder = format!("hyper-{}-{before}", std::process::id());
        assert!(!std::env::temp_dir().join(folder).exists());
    }
}
