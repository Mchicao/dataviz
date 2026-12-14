#![allow(unsafe_code)]

use std::ffi::{OsStr, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::marker::PhantomData;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::System::IO::{
    CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOBOBJECTINFOCLASS, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::SystemServices::{
    JOB_OBJECT_MSG_ACTIVE_PROCESS_LIMIT, JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO,
    JOB_OBJECT_MSG_JOB_MEMORY_LIMIT, JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows_sys::core::BOOL;

use crate::{Command, ObservedLimits, Spawned, Violations};

const REQUIRED_FLAGS: u32 = JOB_OBJECT_LIMIT_JOB_MEMORY
    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
    | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
pub(crate) const KILL_EXIT_CODE: u32 = 0x5A4D_0001;
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

pub(crate) struct Child {
    job: Job,
    process: OwnedHandle,
    pid: u32,
}

struct Job {
    handle: OwnedHandle,
    port: OwnedHandle,
}

pub(crate) fn spawn(command: &Command, memory_bytes: u64) -> io::Result<Spawned> {
    let memory = usize::try_from(memory_bytes).map_err(|_| invalid("memory limit too large"))?;
    let job = Job::create(memory)?;
    let (child, thread, stdin, stdout) = spawn_suspended(job, command)?;
    let observed = assign_and_verify(&child.job, &child.process, memory)?;
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "`thread` is the live primary-thread handle returned by CreateProcessW."
    )]
    if unsafe { ResumeThread(thread.as_raw_handle()) } != 1 {
        return Err(io::Error::other("child was not suspended exactly once"));
    }
    Ok(Spawned {
        child,
        stdin,
        stdout,
        observed,
    })
}

pub fn current_job_limits() -> io::Result<ObservedLimits> {
    let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = query(ptr::null_mut())?;
    Ok(observed(&info))
}

impl Job {
    fn create(memory_bytes: usize) -> io::Result<Self> {
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "null attributes and name create an anonymous, non-inheritable job."
        )]
        let handle = owned(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = REQUIRED_FLAGS;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.JobMemoryLimit = memory_bytes;
        set(&handle, &limits)?;
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "INVALID_HANDLE_VALUE with a null existing port creates a new port."
        )]
        let port =
            owned(unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 1) })?;
        let association = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: ptr::null_mut(),
            CompletionPort: port.as_raw_handle(),
        };
        set(&handle, &association)?;
        Ok(Self { handle, port })
    }
}

fn assign_and_verify(
    job: &Job,
    process: &OwnedHandle,
    memory_bytes: usize,
) -> io::Result<ObservedLimits> {
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "both handles are live and owned by this process."
    )]
    check(unsafe {
        AssignProcessToJobObject(job.handle.as_raw_handle(), process.as_raw_handle())
    })?;
    let mut in_job: BOOL = 0;
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "both handles are live; `in_job` is a live out-parameter."
    )]
    check(unsafe {
        IsProcessInJob(
            process.as_raw_handle(),
            job.handle.as_raw_handle(),
            &mut in_job,
        )
    })?;
    if in_job == 0 {
        return Err(io::Error::other("child is not in the sandbox job"));
    }
    let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = query(job.handle.as_raw_handle())?;
    let basic = &info.BasicLimitInformation;
    if basic.LimitFlags != REQUIRED_FLAGS
        || basic.ActiveProcessLimit != 1
        || info.JobMemoryLimit != memory_bytes
    {
        return Err(io::Error::other(
            "job limits read back differ from the requested limits",
        ));
    }
    Ok(observed(&info))
}

fn observed(info: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION) -> ObservedLimits {
    let flags = info.BasicLimitInformation.LimitFlags;
    let active = flags & JOB_OBJECT_LIMIT_ACTIVE_PROCESS != 0;
    ObservedLimits {
        memory_bytes: if flags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0 {
            info.JobMemoryLimit as u64
        } else {
            0
        },
        max_active_processes: if active {
            info.BasicLimitInformation.ActiveProcessLimit
        } else {
            0
        },
        kill_on_close: flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0,
        breakaway_allowed: flags
            & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK)
            != 0,
    }
}

impl Child {
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn wait(&self, timeout: Duration) -> io::Result<Option<u32>> {
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "the process handle is live."
        )]
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), millis(timeout)) } {
            WAIT_OBJECT_0 => {
                let mut code = 0u32;
                #[expect(
                    clippy::undocumented_unsafe_blocks,
                    reason = "the process handle is live; `code` is a live out-parameter."
                )]
                check(unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) })?;
                Ok(Some(code))
            }
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        #[expect(clippy::undocumented_unsafe_blocks, reason = "the job handle is live.")]
        let job_result =
            check(unsafe { TerminateJobObject(self.job.handle.as_raw_handle(), KILL_EXIT_CODE) });
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "the process handle is live."
        )]
        unsafe {
            TerminateProcess(self.process.as_raw_handle(), KILL_EXIT_CODE)
        };
        job_result
    }

    pub(crate) fn violations(&self, wait: Duration) -> io::Result<Violations> {
        let deadline = Instant::now() + wait;
        let mut found = Violations::default();
        loop {
            let (mut message, mut key) = (0u32, 0usize);
            let mut overlapped: *mut OVERLAPPED = ptr::null_mut();
            let remaining = deadline.saturating_duration_since(Instant::now());
            #[expect(
                clippy::undocumented_unsafe_blocks,
                reason = "the port handle is live and all out-parameters are live locals. For job notifications `overlapped` carries a process id and is never dereferenced."
            )]
            let ok = unsafe {
                GetQueuedCompletionStatus(
                    self.job.port.as_raw_handle(),
                    &mut message,
                    &mut key,
                    &mut overlapped,
                    millis(remaining),
                )
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
                    Ok(found)
                } else {
                    Err(error)
                };
            }
            match message {
                JOB_OBJECT_MSG_JOB_MEMORY_LIMIT | JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT => {
                    found.memory_limit_hit = true
                }
                JOB_OBJECT_MSG_ACTIVE_PROCESS_LIMIT => found.process_limit_hit = true,
                JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO => return Ok(found),
                _ => {}
            }
        }
    }

    pub(crate) fn accounting(&self) -> io::Result<(u64, u32)> {
        let handle = self.job.handle.as_raw_handle();
        let limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = query(handle)?;
        let basic: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = query(handle)?;
        Ok((limits.PeakJobMemoryUsed as u64, basic.TotalProcesses))
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.terminate();
        let _ = self.wait(Duration::from_secs(5));
    }
}

fn spawn_suspended(job: Job, command: &Command) -> io::Result<(Child, OwnedHandle, File, File)> {
    let application = wide(command.exe.as_os_str())?;
    let mut command_line = command_line(command)?;
    let environment = environment_block(&command.env)?;

    let (child_stdin, parent_stdin) = pipe()?;
    let (parent_stdout, child_stdout) = pipe()?;
    let child_stderr: OwnedHandle = OpenOptions::new().write(true).open("NUL")?.into();
    for handle in [&child_stdin, &child_stdout, &child_stderr] {
        set_inheritable(handle)?;
    }
    let inherited = [
        child_stdin.as_raw_handle(),
        child_stdout.as_raw_handle(),
        child_stderr.as_raw_handle(),
    ];
    let attributes = AttributeList::handle_list(&inherited)?;

    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = inherited[0];
    startup.StartupInfo.hStdOutput = inherited[1];
    startup.StartupInfo.hStdError = inherited[2];
    startup.lpAttributeList = attributes.as_ptr();
    let flags = CREATE_SUSPENDED
        | CREATE_UNICODE_ENVIRONMENT
        | EXTENDED_STARTUPINFO_PRESENT
        | DETACHED_PROCESS;
    let mut info = PROCESS_INFORMATION::default();
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "all strings are NUL-terminated UTF-16 buffers that outlive the call (`command_line` is mutable as required), `environment` is a double-NUL terminated block, the attribute list restricts inheritance to `inherited` (which outlives it), and `startup`/`info` are live, correctly sized structs."
    )]
    check(unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            flags,
            environment.as_ptr().cast::<c_void>(),
            ptr::null(),
            &startup.StartupInfo,
            &mut info,
        )
    })?;
    let process = owned(info.hProcess)?;
    let thread = owned(info.hThread)?;
    let child = Child {
        job,
        process,
        pid: info.dwProcessId,
    };
    Ok((
        child,
        thread,
        File::from(parent_stdin),
        File::from(parent_stdout),
    ))
}

struct AttributeList<'a> {
    buffer: Vec<u64>,
    _handles: PhantomData<&'a [HANDLE]>,
}

impl<'a> AttributeList<'a> {
    fn handle_list(handles: &'a [HANDLE]) -> io::Result<Self> {
        let mut size = 0usize;
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "a null list asks only for the required size; the expected failure is ignored."
        )]
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size)
        };
        let mut buffer = vec![0u64; size.div_ceil(size_of::<u64>())];
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "`buffer` is 8-byte aligned and at least `size` bytes long."
        )]
        check(unsafe {
            InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), 1, 0, &mut size)
        })?;
        let list = Self {
            buffer,
            _handles: PhantomData,
        };
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "the list is initialized; `handles` stays borrowed for the list's lifetime, and the size passed is exactly the byte length of that slice."
        )]
        check(unsafe {
            UpdateProcThreadAttribute(
                list.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                ptr::null_mut(),
                ptr::null(),
            )
        })?;
        Ok(list)
    }

    fn as_ptr(&self) -> *mut c_void {
        self.buffer.as_ptr().cast_mut().cast()
    }
}

impl Drop for AttributeList<'_> {
    fn drop(&mut self) {
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "the list was initialized in `handle_list` and is deleted exactly once."
        )]
        unsafe {
            DeleteProcThreadAttributeList(self.as_ptr())
        };
    }
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write): (HANDLE, HANDLE) = (ptr::null_mut(), ptr::null_mut());
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "out-parameters are live locals; null attributes mean non-inheritable handles."
    )]
    check(unsafe { CreatePipe(&mut read, &mut write, ptr::null(), PIPE_BUFFER_BYTES) })?;
    Ok((owned(read)?, owned(write)?))
}

fn set_inheritable(handle: &OwnedHandle) -> io::Result<()> {
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "the handle is live and owned by this process."
    )]
    check(unsafe {
        SetHandleInformation(
            handle.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    })
}

trait JobInfo: Default + Copy {
    const CLASS: JOBOBJECTINFOCLASS;
}

impl JobInfo for JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
    const CLASS: JOBOBJECTINFOCLASS = JobObjectExtendedLimitInformation;
}

impl JobInfo for JOBOBJECT_BASIC_ACCOUNTING_INFORMATION {
    const CLASS: JOBOBJECTINFOCLASS = JobObjectBasicAccountingInformation;
}

impl JobInfo for JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
    const CLASS: JOBOBJECTINFOCLASS = JobObjectAssociateCompletionPortInformation;
}

fn set<T: JobInfo>(job: &OwnedHandle, value: &T) -> io::Result<()> {
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "`value` is a live `T` whose type matches `T::CLASS` and whose exact size is passed."
    )]
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            T::CLASS,
            ptr::from_ref(value).cast(),
            size_of::<T>() as u32,
        )
    })
}

fn query<T: JobInfo>(job: HANDLE) -> io::Result<T> {
    let mut value = T::default();
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "`value` is a live, writable `T` matching `T::CLASS`; the OS writes at most `size_of::<T>()` bytes, and every bit pattern is valid for these integer/pointer structs."
    )]
    check(unsafe {
        QueryInformationJobObject(
            job,
            T::CLASS,
            ptr::from_mut(&mut value).cast(),
            size_of::<T>() as u32,
            ptr::null_mut(),
        )
    })?;
    Ok(value)
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "the handle was just returned by a successful Win32 call and has no other owner."
    )]
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn check(result: BOOL) -> io::Result<()> {
    if result != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn millis(duration: Duration) -> u32 {
    let ms = duration.as_nanos().div_ceil(1_000_000);
    u32::try_from(ms).unwrap_or(u32::MAX - 1).min(u32::MAX - 1)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut units: Vec<u16> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err(invalid("NUL in string"));
    }
    units.push(0);
    Ok(units)
}

fn command_line(command: &Command) -> io::Result<Vec<u16>> {
    let exe: Vec<u16> = command.exe.as_os_str().encode_wide().collect();
    if exe.contains(&(b'"' as u16)) || exe.contains(&0) {
        return Err(invalid("invalid executable path"));
    }
    let mut line = vec![b'"' as u16];
    line.extend(exe);
    line.push(b'"' as u16);
    for arg in &command.args {
        line.push(b' ' as u16);
        append_argument(&mut line, arg)?;
    }
    line.push(0);
    Ok(line)
}

fn append_argument(line: &mut Vec<u16>, arg: &OsStr) -> io::Result<()> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let units: Vec<u16> = arg.encode_wide().collect();
    if units.contains(&0) {
        return Err(invalid("NUL in argument"));
    }
    let needs_quotes = units.is_empty()
        || units
            .iter()
            .any(|&c| matches!(c, 0x20 | 0x09 | 0x0A | 0x0B) || c == QUOTE);
    if !needs_quotes {
        line.extend(units);
        return Ok(());
    }
    line.push(QUOTE);
    let mut backslashes = 0usize;
    for c in units {
        match c {
            BACKSLASH => backslashes += 1,
            QUOTE => {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2 + 1));
                line.push(QUOTE);
                backslashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
                line.push(c);
                backslashes = 0;
            }
        }
    }
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
    line.push(QUOTE);
    Ok(())
}

fn environment_block(env: &[(std::ffi::OsString, std::ffi::OsString)]) -> io::Result<Vec<u16>> {
    let mut block = Vec::new();
    for (key, value) in env {
        let mut key = wide(key)?;
        key.pop();
        if key.is_empty() || key.contains(&(b'=' as u16)) {
            return Err(invalid("invalid environment variable name"));
        }
        block.extend(key);
        block.push(b'=' as u16);
        block.extend(wide(value)?);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suspended_self(job: Job) -> (Child, OwnedHandle) {
        let exe = std::env::current_exe().expect("test executable path");
        let (child, thread, _, _) =
            spawn_suspended(job, &Command::new(exe)).expect("spawn suspended");
        (child, thread)
    }

    #[test]
    fn completion_drain_distinguishes_timeout_from_a_failed_wait() {
        let (mut child, _thread) = suspended_self(Job::create(64 << 20).unwrap());
        assert!(child.violations(Duration::ZERO).is_ok());
        child.job.port = child.process.try_clone().unwrap();
        let error = child.violations(Duration::ZERO).unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            Some(windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE as i32)
        );
    }

    #[test]
    fn a_full_job_refuses_a_second_process_and_the_refused_child_is_killed() {
        let memory = 64 << 20;
        let (first, _t1) = suspended_self(Job::create(memory).unwrap());
        assign_and_verify(&first.job, &first.process, memory).expect("first assignment");

        let (second, _t2) = suspended_self(Job::create(memory).unwrap());
        let refused = assign_and_verify(&first.job, &second.process, memory);
        assert!(
            refused.is_err(),
            "ACTIVE_PROCESS_LIMIT=1 must refuse a second process"
        );

        second.terminate().ok();
        assert!(
            second.wait(Duration::from_secs(5)).unwrap().is_some(),
            "refused child must be gone"
        );
    }

    #[test]
    fn limits_that_differ_from_the_request_fail_verification() {
        let (child, _thread) = suspended_self(Job::create(64 << 20).unwrap());
        assert!(assign_and_verify(&child.job, &child.process, 128 << 20).is_err());
    }

    #[test]
    fn environment_block_is_double_nul_terminated() {
        assert_eq!(environment_block(&[]).unwrap(), vec![0, 0]);
        let block = environment_block(&[("A".into(), "b".into())]).unwrap();
        assert_eq!(String::from_utf16(&block).unwrap(), "A=b\0\0");
        assert!(environment_block(&[("A=B".into(), "c".into())]).is_err());
    }
}
