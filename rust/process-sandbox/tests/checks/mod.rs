use std::io::{ErrorKind, Read};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use dataviz_process_sandbox::{Confinement, HyperServer, confine, protect_credentials, start};
use tempfile::TempDir;

const PROBE: &str = "DATAVIZ_SANDBOX_PROBE";
const FOLDER: &str = "DATAVIZ_SANDBOX_FOLDER";
const PARENT: &str = "DATAVIZ_SANDBOX_PARENT";
const HYPERD: &str = "DATAVIZ_TEST_HYPERD_PATH";
const UNSUPPORTED_FAMILY: i32 = 97;

pub fn run() {
    match std::env::var(PROBE).as_deref() {
        Ok("files") => files_and_network(&probed_folder()),
        Ok("hyper") => hyper(&probed_folder()),
        Ok("threads") => threads(&probed_folder()),
        Ok(_) => {}
        Err(_) => {
            protect_credentials().unwrap();
            passes("files");
            passes("threads");
            if std::env::var_os(HYPERD).is_some() {
                passes("hyper");
            }
            stopping_a_group_ends_every_descendant();
        }
    }
}

fn probed_folder() -> PathBuf {
    PathBuf::from(std::env::var_os(FOLDER).unwrap())
}

fn passes(probe: &str) {
    let folder = TempDir::new().unwrap();
    for name in ["input", "work"] {
        std::fs::create_dir(folder.path().join(name)).unwrap();
    }
    std::fs::write(folder.path().join("input/source"), "source").unwrap();
    std::fs::write(folder.path().join("secret"), "secret").unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .env(PROBE, probe)
        .env(FOLDER, folder.path())
        .env(PARENT, std::process::id().to_string())
        .env("TMPDIR", folder.path().join("work"))
        .status()
        .unwrap();
    assert!(status.success(), "{probe}: {status}");
}

fn confined(folder: &Path, programs: Vec<PathBuf>) -> Result<(), String> {
    confine(&Confinement {
        input: folder.join("input"),
        work: folder.join("work"),
        programs,
        cpu_seconds: 60,
    })
}

fn is_denied<T>(result: std::io::Result<T>) -> bool {
    matches!(result, Err(error) if error.kind() == ErrorKind::PermissionDenied)
}

fn files_and_network(folder: &Path) {
    let (input, work) = (folder.join("input"), folder.join("work"));
    confined(folder, Vec::new()).unwrap();
    assert_eq!(std::fs::read(input.join("source")).unwrap(), b"source");
    assert!(is_denied(std::fs::write(input.join("source"), "changed")));
    assert!(is_denied(std::fs::read(folder.join("secret"))));
    assert!(std::fs::read("/etc/hostname").is_err());
    std::os::unix::fs::symlink(folder.join("secret"), work.join("link")).unwrap();
    assert!(is_denied(std::fs::read(work.join("link"))));
    std::fs::write(work.join("result"), "result").unwrap();
    let parent = std::env::var(PARENT).unwrap();
    for file in ["environ", "mem", "maps", "cwd/Cargo.toml"] {
        assert!(std::fs::read(format!("/proc/{parent}/{file}")).is_err());
    }
    let no_family = |error: std::io::Error| error.raw_os_error() == Some(UNSUPPORTED_FAMILY);
    assert!(TcpListener::bind("127.0.0.1:0").is_err_and(no_family));
    assert!(TcpStream::connect("127.0.0.1:9").is_err_and(no_family));
    assert!(UdpSocket::bind("127.0.0.1:0").is_err_and(no_family));
    assert!(UdpSocket::bind("[::1]:0").is_err_and(no_family));
    UnixListener::bind(work.join("socket")).unwrap();
    let inner = Command::new("/proc/self/exe").env(PROBE, "none").status();
    assert!(inner.is_ok_and(|status| status.success()));
}

fn threads(folder: &Path) {
    let (stop, stopped) = mpsc::channel::<()>();
    let waiting = std::thread::spawn(move || stopped.recv());
    assert!(confined(folder, Vec::new()).is_err_and(|reason| reason.contains("threads")));
    drop(stop);
    assert!(waiting.join().unwrap().is_err());
}

fn hyper(folder: &Path) {
    let hyperd = PathBuf::from(std::env::var_os(HYPERD).unwrap());
    confined(folder, vec![hyperd.clone()]).unwrap();
    let logs = folder.join("work").display().to_string();
    let settings = [
        ("init_user", "tableau_internal_user"),
        ("no_password", ""),
        ("skip_license", ""),
        ("log_dir", logs.as_str()),
    ];
    let server = HyperServer::start(&hyperd, settings).unwrap();
    assert!(server.endpoint().starts_with("tab.domain://"));
    server.shutdown(Duration::from_secs(5)).unwrap();
}

fn stopping_a_group_ends_every_descendant() {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "sleep 60 & sleep 60 & echo $!; wait"])
        .stdout(Stdio::piped());
    let (sender, finished) = mpsc::channel();
    let (group, output) = start(command, move |status| {
        let _ = sender.send(status.is_ok_and(|status| status.success()));
    })
    .unwrap();
    let mut output = output.unwrap();
    output.read_exact(&mut [0u8; 1]).unwrap();
    group.stop();
    assert_eq!(finished.recv_timeout(Duration::from_secs(10)), Ok(false));
    output.read_to_end(&mut Vec::new()).unwrap();
}
