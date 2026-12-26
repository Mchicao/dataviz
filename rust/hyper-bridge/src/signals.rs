use std::io::Error;
use std::mem::zeroed;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

const STOPS: [i32; 2] = [libc::SIGINT, libc::SIGTERM];

static TURN: Mutex<()> = Mutex::new(());
static RECEIVED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

extern "C" fn remember(signal: i32) {
    for (stop, received) in STOPS.iter().zip(&RECEIVED) {
        if *stop == signal {
            received.store(true, Ordering::SeqCst);
        }
    }
}

struct Held {
    mask: libc::sigset_t,
    actions: Vec<(i32, libc::sigaction)>,
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &raw const self.mask, null_mut());
            for (signal, action) in &self.actions {
                libc::sigaction(*signal, action, null_mut());
            }
            for (stop, received) in STOPS.iter().zip(&RECEIVED) {
                if received.swap(false, Ordering::SeqCst) {
                    libc::kill(libc::getpid(), *stop);
                }
            }
        }
    }
}

pub fn with_stops_unblocked<T>(launch: impl FnOnce() -> T) -> Result<T, String> {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let _held = unsafe {
        let mut stops: libc::sigset_t = zeroed();
        libc::sigemptyset(&raw mut stops);
        let mut held = Held {
            mask: zeroed(),
            actions: Vec::new(),
        };
        if libc::pthread_sigmask(libc::SIG_BLOCK, &raw const stops, &raw mut held.mask) != 0 {
            return Err("The signal mask cannot be read".to_owned());
        }
        for signal in STOPS {
            if libc::sigismember(&raw const held.mask, signal) == 1 {
                let mut catching: libc::sigaction = zeroed();
                catching.sa_sigaction = remember as extern "C" fn(i32) as libc::sighandler_t;
                catching.sa_flags = libc::SA_RESTART;
                let mut before: libc::sigaction = zeroed();
                if libc::sigaction(signal, &raw const catching, &raw mut before) != 0 {
                    return Err(Error::last_os_error().to_string());
                }
                held.actions.push((signal, before));
                libc::sigaddset(&raw mut stops, signal);
            }
        }
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const stops, null_mut());
        held
    };
    Ok(launch())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    fn is_member(set: &libc::sigset_t, signal: i32) -> bool {
        unsafe { libc::sigismember(set, signal) == 1 }
    }

    #[test]
    fn a_child_can_be_stopped_while_the_caller_keeps_its_mask() {
        unsafe {
            let mut set: libc::sigset_t = zeroed();
            libc::sigemptyset(&raw mut set);
            libc::sigaddset(&raw mut set, libc::SIGTERM);
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, null_mut());
        }
        let mut child = with_stops_unblocked(|| Command::new("sleep").arg("20").spawn())
            .unwrap()
            .unwrap();
        let (mask, action) = unsafe {
            libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGTERM);
            let mut mask: libc::sigset_t = zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, null_mut(), &raw mut mask);
            let mut action: libc::sigaction = zeroed();
            libc::sigaction(libc::SIGTERM, null_mut(), &raw mut action);
            (mask, action)
        };
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert!(is_member(&mask, libc::SIGTERM));
        assert_eq!(action.sa_sigaction, libc::SIG_DFL);
    }
}
