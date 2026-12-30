use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const CREATE_RULESET_VERSION: libc::c_ulong = 1;
const RULE_PATH_BENEATH: libc::c_ulong = 1;

const EXECUTE: u64 = 1;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const MAKE_SYM: u64 = 1 << 12;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
const IOCTL_DEVICE: u64 = 1 << 15;
const MINIMUM_VERSION: i64 = 3;
const MINIMUM_RIGHTS: u64 = (1 << 15) - 1;

const BIND_AND_CONNECT_TCP: u64 = 0b11;
const ABSTRACT_SOCKETS_AND_SIGNALS: u64 = 0b11;

const READ: u64 = READ_FILE | READ_DIR;
const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEVICE;
const WORK: u64 = READ
    | WRITE_FILE
    | REMOVE_DIR
    | REMOVE_FILE
    | MAKE_DIR
    | MAKE_REG
    | MAKE_SOCK
    | MAKE_SYM
    | REFER
    | TRUNCATE;

const LIBRARIES: [&str; 4] = ["/usr/lib", "/usr/lib64", "/lib", "/lib64"];
const READABLE: [&str; 12] = [
    "/etc/ld.so.cache",
    "/etc/localtime",
    "/etc/nsswitch.conf",
    "/etc/passwd",
    "/etc/group",
    "/usr/share/zoneinfo",
    "/proc",
    "/sys/devices/system/cpu",
    "/sys/fs/cgroup",
    "/dev/urandom",
    "/dev/random",
    "/dev/zero",
];

#[repr(C)]
struct RulesetAttributes {
    files: u64,
    network: u64,
    scopes: u64,
}

#[repr(C, packed)]
struct PathRule {
    access: u64,
    parent: i32,
}

fn checked(result: libc::c_long, step: &str) -> Result<libc::c_long, String> {
    if result < 0 {
        Err(format!("{step}: {}", Error::last_os_error()))
    } else {
        Ok(result)
    }
}

fn version() -> Result<i64, String> {
    let found = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttributes>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    supported(checked(found, "Landlock is not available")?)
}

fn supported(version: i64) -> Result<i64, String> {
    if version < MINIMUM_VERSION {
        return Err(format!(
            "Landlock ABI version {MINIMUM_VERSION} or later (Linux 6.2) is required, but this kernel offers version {version}"
        ));
    }
    Ok(version)
}

fn handled(version: i64) -> RulesetAttributes {
    RulesetAttributes {
        files: if version >= 5 {
            MINIMUM_RIGHTS | IOCTL_DEVICE
        } else {
            MINIMUM_RIGHTS
        },
        network: if version >= 4 {
            BIND_AND_CONNECT_TCP
        } else {
            0
        },
        scopes: if version >= 6 {
            ABSTRACT_SOCKETS_AND_SIGNALS
        } else {
            0
        },
    }
}

fn attributes_size(version: i64) -> usize {
    match version {
        ..4 => 8,
        4..6 => 16,
        _ => 24,
    }
}

struct Ruleset {
    descriptor: OwnedFd,
    files: u64,
}

impl Ruleset {
    fn new() -> Result<Self, String> {
        let version = version()?;
        let attributes = handled(version);
        let descriptor = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const attributes,
                attributes_size(version),
                0 as libc::c_ulong,
            )
        };
        let descriptor = i32::try_from(checked(descriptor, "landlock_create_ruleset")?)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            descriptor: unsafe { OwnedFd::from_raw_fd(descriptor) },
            files: attributes.files,
        })
    }

    fn allow(&self, path: &Path, rights: u64) -> Result<(), String> {
        let opened = open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        self.allow_opened(&opened, path, rights)
    }

    fn allow_present(&self, path: &Path, rights: u64) -> Result<(), String> {
        match open(path) {
            Ok(opened) => self.allow_opened(&opened, path, rights),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    fn allow_opened(&self, opened: &File, path: &Path, rights: u64) -> Result<(), String> {
        let is_directory = opened
            .metadata()
            .map_err(|error| format!("{}: {error}", path.display()))?
            .is_dir();
        let possible = if is_directory { u64::MAX } else { FILE_RIGHTS };
        let rule = PathRule {
            access: rights & self.files & possible,
            parent: opened.as_raw_fd(),
        };
        let added = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                self.descriptor.as_raw_fd(),
                RULE_PATH_BENEATH,
                &raw const rule,
                0 as libc::c_ulong,
            )
        };
        checked(added, "landlock_add_rule").map(|_| ())
    }

    fn enforce(&self) -> Result<(), String> {
        let enforced = unsafe {
            libc::syscall(
                libc::SYS_landlock_restrict_self,
                self.descriptor.as_raw_fd(),
                0 as libc::c_ulong,
            )
        };
        checked(enforced, "landlock_restrict_self").map(|_| ())
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
}

pub fn restrict(input: &Path, work: &Path, programs: &[&Path]) -> Result<(), String> {
    let rules = Ruleset::new()?;
    for path in LIBRARIES {
        rules.allow_present(Path::new(path), READ | EXECUTE)?;
    }
    for path in READABLE {
        rules.allow_present(Path::new(path), READ)?;
    }
    rules.allow_present(Path::new("/dev/null"), READ | WRITE_FILE)?;
    for program in programs {
        rules.allow(program, READ_FILE | EXECUTE)?;
    }
    rules.allow(input, READ)?;
    rules.allow(work, WORK)?;
    rules.enforce()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_kernels_only_add_restrictions() {
        let mut before = WORK | EXECUTE;
        for version in MINIMUM_VERSION..=8 {
            let found = handled(version);
            assert_eq!(found.files & before, before);
            assert_eq!(found.network != 0, attributes_size(version) >= 16);
            assert_eq!(found.scopes != 0, attributes_size(version) == 24);
            before = found.files;
        }
        assert_eq!(before, (1 << 16) - 1);
        assert_eq!(size_of::<PathRule>(), 12);
    }

    #[test]
    fn older_kernels_are_refused() {
        for version in 0..MINIMUM_VERSION {
            let reason = supported(version).unwrap_err();
            assert!(reason.contains("version 3 or later"), "{reason}");
            assert!(
                reason.ends_with(&format!("offers version {version}")),
                "{reason}"
            );
        }
        assert_eq!(supported(3), Ok(3));
        assert_eq!(supported(8), Ok(8));
    }
}
