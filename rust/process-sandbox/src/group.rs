use std::io;
use std::process::{Child, ChildStdout, Command, ExitStatus};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const CLEANUP: Duration = Duration::from_secs(10);

type Leader = Arc<Mutex<Option<u32>>>;

#[derive(Debug)]
pub struct ProcessGroup {
    leader: Leader,
    ended: Mutex<Receiver<()>>,
}

impl ProcessGroup {
    pub fn stop(&self) {
        let leader = self.leader.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(leader) = *leader {
            kill(leader);
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.stop();
        let ended = self.ended.get_mut().unwrap_or_else(PoisonError::into_inner);
        let _ = ended.recv_timeout(CLEANUP);
    }
}

pub fn start(
    mut command: Command,
    finished: impl FnOnce(io::Result<ExitStatus>) + Send + 'static,
) -> io::Result<(ProcessGroup, Option<ChildStdout>)> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let leader = Leader::default();
    let shared = Arc::clone(&leader);
    let (started, start) = mpsc::channel();
    let (end, ended) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("process-group".to_owned())
        .spawn(move || {
            let _end = end;
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    let _ = started.send(Err(error));
                    return;
                }
            };
            drop(command);
            let id = child.id();
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
            let _ = started.send(Ok(child.stdout.take()));
            wait_for_exit(&mut child);
            let mut held = shared.lock().unwrap_or_else(PoisonError::into_inner);
            *held = None;
            let status = finish(&mut child);
            drop(held);
            finished(status);
        })?;
    let output = start
        .recv()
        .map_err(|_| io::Error::other("the process owner ended"))??;
    let group = ProcessGroup {
        leader,
        ended: Mutex::new(ended),
    };
    Ok((group, output))
}

#[cfg(unix)]
fn process(id: u32) -> Option<rustix::process::Pid> {
    i32::try_from(id)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
}

#[cfg(unix)]
fn kill(leader: u32) {
    if let Some(leader) = process(leader) {
        let _ = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL);
    }
}

#[cfg(unix)]
fn wait_for_exit(child: &mut Child) {
    use rustix::process::{WaitId, WaitIdOptions, waitid};

    let Some(leader) = process(child.id()) else {
        return;
    };
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    while let Err(rustix::io::Errno::INTR) = waitid(WaitId::Pid(leader), options) {}
}

#[cfg(unix)]
fn finish(child: &mut Child) -> io::Result<ExitStatus> {
    use rustix::process::{WaitOptions, waitpgid};

    const PAUSE: Duration = Duration::from_millis(5);
    const ATTEMPTS: u32 = 400;

    let leader = child.id();
    kill(leader);
    let status = child.wait();
    if let Some(leader) = process(leader) {
        let mut attempts = 0;
        while attempts < ATTEMPTS {
            match waitpgid(leader, WaitOptions::NOHANG) {
                Ok(Some(_)) | Err(rustix::io::Errno::INTR) => {}
                Ok(None) => {
                    attempts += 1;
                    std::thread::sleep(PAUSE);
                }
                Err(_) => break,
            }
        }
    }
    status
}

#[cfg(not(unix))]
fn kill(leader: u32) {
    use std::process::Stdio;

    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &leader.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn wait_for_exit(child: &mut Child) {
    let _ = child.wait();
}

#[cfg(not(unix))]
fn finish(child: &mut Child) -> io::Result<ExitStatus> {
    child.wait()
}
