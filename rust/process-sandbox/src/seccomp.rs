use std::io::Error;

use libc::{c_int, c_long, c_uint, c_ulong, sock_filter, sock_fprog};

const NUMBER_OFFSET: u32 = 0;
const ARCHITECTURE_OFFSET: u32 = 4;
const FIRST_ARGUMENT_OFFSET: u32 = 16;

#[cfg(target_arch = "x86_64")]
const ARCHITECTURE: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const ARCHITECTURE: u32 = 0xC000_00B7;
#[cfg(target_arch = "x86_64")]
const FIRST_X32_CALL: u32 = 0x4000_0000;

const NAMESPACES: c_int = libc::CLONE_NEWNS
    | libc::CLONE_NEWCGROUP
    | libc::CLONE_NEWUTS
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUSER
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWNET;

const REFUSED: [c_long; 48] = [
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_process_madvise,
    libc::SYS_process_mrelease,
    libc::SYS_pidfd_getfd,
    libc::SYS_kcmp,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_io_uring_setup,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_move_mount,
    libc::SYS_open_tree,
    libc::SYS_fsopen,
    libc::SYS_fsconfig,
    libc::SYS_fsmount,
    libc::SYS_fspick,
    libc::SYS_mount_setattr,
    libc::SYS_pivot_root,
    libc::SYS_chroot,
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_kexec_load,
    libc::SYS_kexec_file_load,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    libc::SYS_swapon,
    libc::SYS_swapoff,
    libc::SYS_reboot,
    libc::SYS_acct,
    libc::SYS_quotactl,
    libc::SYS_quotactl_fd,
    libc::SYS_name_to_handle_at,
    libc::SYS_open_by_handle_at,
    libc::SYS_lookup_dcookie,
    libc::SYS_personality,
    libc::SYS_setsid,
    libc::SYS_setpgid,
    libc::SYS_sethostname,
    libc::SYS_setdomainname,
    libc::SYS_settimeofday,
    libc::SYS_clock_settime,
];

fn step(code: u32, value: u32) -> sock_filter {
    jump(code, value, 0, 0)
}

fn jump(code: u32, value: u32, matched: u8, other: u8) -> sock_filter {
    sock_filter {
        code: code as u16,
        jt: matched,
        jf: other,
        k: value,
    }
}

fn load(offset: u32) -> sock_filter {
    step(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, offset)
}

fn answer(value: u32) -> sock_filter {
    step(libc::BPF_RET | libc::BPF_K, value)
}

fn refuse(error: c_int) -> sock_filter {
    answer(libc::SECCOMP_RET_ERRNO | error as u32)
}

fn is_equal(value: u32, matched: u8, other: u8) -> sock_filter {
    jump(
        libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
        value,
        matched,
        other,
    )
}

fn program() -> Vec<sock_filter> {
    let mut steps = vec![
        load(ARCHITECTURE_OFFSET),
        is_equal(ARCHITECTURE, 1, 0),
        answer(libc::SECCOMP_RET_KILL_PROCESS),
        load(NUMBER_OFFSET),
    ];
    #[cfg(target_arch = "x86_64")]
    steps.extend([
        jump(
            libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K,
            FIRST_X32_CALL,
            0,
            1,
        ),
        refuse(libc::ENOSYS),
    ]);
    steps.extend([
        is_equal(libc::SYS_clone3 as u32, 0, 1),
        refuse(libc::ENOSYS),
    ]);
    for call in REFUSED {
        steps.extend([is_equal(call as u32, 0, 1), refuse(libc::EPERM)]);
    }
    for call in [libc::SYS_socket, libc::SYS_socketpair] {
        steps.extend([
            is_equal(call as u32, 0, 4),
            load(FIRST_ARGUMENT_OFFSET),
            is_equal(libc::AF_UNIX as u32, 0, 1),
            answer(libc::SECCOMP_RET_ALLOW),
            refuse(libc::EAFNOSUPPORT),
        ]);
    }
    steps.extend([
        is_equal(libc::SYS_clone as u32, 0, 3),
        load(FIRST_ARGUMENT_OFFSET),
        jump(
            libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K,
            NAMESPACES as u32,
            0,
            1,
        ),
        refuse(libc::EPERM),
        answer(libc::SECCOMP_RET_ALLOW),
    ]);
    steps
}

fn system_failure(step: &str) -> String {
    format!("{step}: {}", Error::last_os_error())
}

pub fn close_inherited_files() -> Result<(), String> {
    let closed =
        unsafe { libc::syscall(libc::SYS_close_range, 3 as c_uint, c_uint::MAX, 0 as c_uint) };
    if closed == 0 {
        Ok(())
    } else {
        Err(system_failure("close_range"))
    }
}

pub fn forbid_new_privileges() -> Result<(), String> {
    let (on, unused): (c_ulong, c_ulong) = (1, 0);
    let set = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, on, unused, unused, unused) };
    if set == 0 {
        Ok(())
    } else {
        Err(system_failure("PR_SET_NO_NEW_PRIVS"))
    }
}

pub fn restrict() -> Result<(), String> {
    let mut steps = program();
    let filter = sock_fprog {
        len: u16::try_from(steps.len()).map_err(|error| error.to_string())?,
        filter: steps.as_mut_ptr(),
    };
    let applied = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_TSYNC,
            &raw const filter,
        )
    };
    if applied == 0 {
        Ok(())
    } else {
        Err(system_failure("seccomp"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decide(number: c_long, first_argument: u32) -> u32 {
        let steps = program();
        let (mut at, mut held) = (0usize, 0u32);
        loop {
            let found = steps[at];
            at += 1;
            let taken = match u32::from(found.code) {
                code if code == libc::BPF_LD | libc::BPF_W | libc::BPF_ABS => {
                    held = match found.k {
                        NUMBER_OFFSET => number as u32,
                        ARCHITECTURE_OFFSET => ARCHITECTURE,
                        FIRST_ARGUMENT_OFFSET => first_argument,
                        other => panic!("unexpected offset {other}"),
                    };
                    continue;
                }
                code if code == libc::BPF_RET | libc::BPF_K => return found.k,
                code if code == libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K => held == found.k,
                code if code == libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K => held >= found.k,
                code if code == libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K => held & found.k != 0,
                other => panic!("unexpected instruction {other}"),
            };
            at += usize::from(if taken { found.jt } else { found.jf });
        }
    }

    #[test]
    fn only_local_sockets_and_plain_processes_are_allowed() {
        let refused = |error: c_int| libc::SECCOMP_RET_ERRNO | error as u32;
        for call in [libc::SYS_socket, libc::SYS_socketpair] {
            assert_eq!(decide(call, libc::AF_UNIX as u32), libc::SECCOMP_RET_ALLOW);
            for family in [
                libc::AF_INET,
                libc::AF_INET6,
                libc::AF_NETLINK,
                libc::AF_PACKET,
            ] {
                assert_eq!(decide(call, family as u32), refused(libc::EAFNOSUPPORT));
            }
        }
        for call in REFUSED {
            assert_eq!(decide(call, 0), refused(libc::EPERM));
        }
        assert_eq!(decide(libc::SYS_clone3, 0), refused(libc::ENOSYS));
        assert_eq!(
            decide(libc::SYS_clone, libc::CLONE_NEWUSER as u32),
            refused(libc::EPERM)
        );
        for call in [
            libc::SYS_clone,
            libc::SYS_read,
            libc::SYS_openat,
            libc::SYS_execve,
        ] {
            assert_eq!(decide(call, libc::CLONE_VM as u32), libc::SECCOMP_RET_ALLOW);
        }
    }
}
