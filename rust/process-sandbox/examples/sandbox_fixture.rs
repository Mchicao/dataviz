#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::process::{Command, ExitCode};
use std::time::Duration;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out = io::stdout().lock();
    match args.first().map(String::as_str).unwrap_or("") {
        "noop" => {}
        "exit" => return ExitCode::from(args[1].parse::<u8>().unwrap()),
        "pid-then-hang" => {
            writeln!(out, "{}", std::process::id()).unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_secs(3600));
        }
        "alloc" => {
            let mib: usize = args[1].parse().unwrap();
            let exit_after_failure: u8 = args[2].parse().unwrap();
            let chunk_mib: usize = args.get(3).map_or(1, |c| c.parse().unwrap());
            writeln!(out, "start").unwrap();
            let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(mib / chunk_mib);
            for i in 0..mib / chunk_mib {
                let mut chunk = Vec::new();
                if chunk.try_reserve_exact(chunk_mib << 20).is_err() {
                    drop(chunks);
                    writeln!(out, "alloc-failed {i}").unwrap();
                    return ExitCode::from(exit_after_failure);
                }
                chunk.resize(chunk_mib << 20, 1);
                chunks.push(chunk);
            }
            writeln!(out, "alloc-ok").unwrap();
        }
        "flood-stdout" => loop {
            if out.write_all(&[b'x'; 64 * 1024]).is_err() {
                return ExitCode::from(9);
            }
        },
        "flood-stderr" => {
            let mib: usize = args[1].parse().unwrap();
            let mut err = io::stderr().lock();
            for _ in 0..mib {
                err.write_all(&[b'e'; 1 << 20]).unwrap();
            }
            writeln!(out, "done").unwrap();
        }
        "spawn" => {
            let exe = std::env::current_exe().unwrap();
            let result = Command::new(exe).arg("noop").spawn();
            writeln!(
                out,
                "{}",
                if result.is_err() {
                    "spawn-refused"
                } else {
                    "spawn-allowed"
                }
            )
            .unwrap();
            if let Ok(mut child) = result {
                let _ = child.wait();
            }
        }
        "echo" => {
            io::copy(&mut io::stdin().lock(), &mut out).unwrap();
        }
        "attest" => {
            let mut hello = [0u8; 1];
            io::stdin().read_exact(&mut hello).unwrap();
            let limits = process_sandbox::current_job_limits().unwrap();
            writeln!(
                out,
                "ready memory={} processes={} kill_on_close={} breakaway={}",
                limits.memory_bytes,
                limits.max_active_processes,
                limits.kill_on_close,
                limits.breakaway_allowed
            )
            .unwrap();
            out.flush().unwrap();
            let mut secret = Vec::new();
            io::stdin().read_to_end(&mut secret).unwrap();
            writeln!(out, "secret-bytes={}", secret.len()).unwrap();
        }
        "env" => {
            for (key, value) in std::env::vars_os() {
                writeln!(out, "{}={}", key.to_string_lossy(), value.to_string_lossy()).unwrap();
            }
        }
        "args" => {
            for arg in &args[1..] {
                writeln!(out, "{arg:?}").unwrap();
            }
        }
        _ => return ExitCode::from(64),
    }
    ExitCode::SUCCESS
}
