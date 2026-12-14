use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::domain::AppError;

/// Hard per-worker memory ceiling (512 MiB, `AI_PIPELINE.md` §2.2).
pub const WORKER_MEMORY_LIMIT_BYTES: u64 = 512 * 1024 * 1024;

/// Linux `RLIMIT_AS` virtual address space cap (1024 MiB, `AI_PIPELINE.md` §2.2).
pub const WORKER_LINUX_RLIMIT_AS_BYTES: u64 = 1024 * 1024 * 1024;

/// Clean-recycle RSS threshold (384 MiB, `AI_PIPELINE.md` §2.2).
pub const WORKER_RECYCLE_RSS_BYTES: u64 = 384 * 1024 * 1024;

/// Clean-recycle job count threshold (200 jobs, `AI_PIPELINE.md` §2.2).
pub const WORKER_RECYCLE_JOB_COUNT: u64 = 200;

/// Strict per-worker `stderr` capture ring buffer cap (64 KiB, `AI_PIPELINE.md` §2.2).
pub const STDERR_RING_BUFFER_BYTES: usize = 64 * 1024;

/// Scrub proxy environment variables so worker child processes never inherit proxy configuration.
pub fn scrub_network_env(cmd: &mut Command) {
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("NO_PROXY", "*");
    cmd.env("no_proxy", "*");
}

/// Strictly bounded ring buffer (`64 KiB` max) capturing child `stderr` diagnostics without
/// ever allowing a noisy or hostile file parse to exhaust host memory or stall the pipe.
#[derive(Debug, Clone)]
pub struct StderrRingBuffer {
    cap: usize,
    inner: Arc<Mutex<VecDeque<u8>>>,
}

impl StderrRingBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(cap.min(4096)))),
        }
    }

    pub fn push_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };

        if bytes.len() >= self.cap {
            guard.clear();
            let start = bytes.len() - self.cap;
            guard.extend(&bytes[start..]);
            return;
        }

        let needed = guard.len().saturating_add(bytes.len());
        if needed > self.cap {
            let drop_count = needed - self.cap;
            guard.drain(..drop_count);
        }
        guard.extend(bytes);
    }

    pub fn snapshot_lossy(&self) -> String {
        let Ok(guard) = self.inner.lock() else {
            return String::new();
        };
        let (a, b) = guard.as_slices();
        let mut bytes = Vec::with_capacity(guard.len());
        bytes.extend_from_slice(a);
        bytes.extend_from_slice(b);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Spawn an async background drain task that continuously reads `stderr` into the bounded
/// ring buffer until EOF so the child never blocks on a full OS pipe buffer.
pub fn spawn_stderr_drain<R>(mut stderr: R, buffer: StderrRingBuffer) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    buffer.push_bytes(&chunk[..n]);
                }
                Err(_) => break,
            }
        }
    })
}

/// Configure OS-level pre-spawn process containment on a `tokio::process::Command`.
pub fn configure_command_containment(
    cmd: &mut Command,
    _memory_limit_bytes: u64,
    rlimit_as_bytes: u64,
) {
    scrub_network_env(cmd);

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let _ = rlimit_as_bytes;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    #[cfg(target_os = "linux")]
    {
        let parent_pid = unsafe { libc::getpid() };
        // SAFETY: `pre_exec` runs in the forked child before `execve` and only invokes
        // async-signal-safe syscalls (`setpgid`, `prctl`, `getppid`, `_exit`, `getrlimit`, `setrlimit`).
        unsafe {
            cmd.pre_exec(move || {
                // 1. Place child in its own process group so `kill(-pgid, SIGKILL)` kills the whole tree.
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                // 2. Ensure child dies immediately if supervisor process crashes or exits.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Guard against the race where parent already exited before `prctl` executed.
                if libc::getppid() != parent_pid {
                    libc::_exit(127);
                }

                // 3. Apply `RLIMIT_AS` (clamped against any stricter existing hard limit).
                let mut current: libc::rlimit = std::mem::zeroed();
                if libc::getrlimit(libc::RLIMIT_AS, &mut current) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let ceiling = current.rlim_max.min(rlimit_as_bytes as libc::rlim_t);
                current.rlim_cur = current.rlim_cur.min(ceiling);
                current.rlim_max = ceiling;
                if libc::setrlimit(libc::RLIMIT_AS, &current) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                Ok(())
            });
        }
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = rlimit_as_bytes;
    }
}

/// Platform-specific process-tree containment handle attached to a running worker child.
///
/// - **Windows:** Win32 Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and
///   `JOB_OBJECT_LIMIT_PROCESS_MEMORY` (`512 MiB` default). Dropping or calling
///   `terminate_tree()` kills the entire worker process tree.
/// - **Linux:** Process group (`-pgid`) + `PR_SET_PDEATHSIG(SIGKILL)` + `RLIMIT_AS` +
///   `/proc/<pid>/statm` RSS inspection. Dropping or calling `terminate_tree()` sends
///   `SIGKILL` to `-pgid`.
#[derive(Debug)]
pub struct WorkerContainment {
    pid: u32,
    #[cfg(windows)]
    job: Option<WindowsJobObject>,
    terminated: bool,
}

#[cfg(windows)]
#[derive(Debug)]
struct WindowsJobObject {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
// SAFETY: A Win32 Job Object HANDLE is kernel-managed and safe to transfer/close across threads.
unsafe impl Send for WindowsJobObject {}
#[cfg(windows)]
unsafe impl Sync for WindowsJobObject {}

#[cfg(windows)]
impl Drop for WindowsJobObject {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

impl WorkerContainment {
    /// Attach OS containment to a freshly spawned `tokio::process::Child`.
    pub fn attach(
        child: &tokio::process::Child,
        memory_limit_bytes: u64,
    ) -> Result<Self, AppError> {
        let pid = child.id().unwrap_or(0);

        #[cfg(windows)]
        {
            use std::mem::{size_of, zeroed};
            use std::ptr;
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, SetInformationJobObject,
            };

            let raw_child_handle = child.raw_handle().ok_or_else(|| {
                AppError::WorkerCrashed(
                    "spawned worker child exited before Job Object attach".into(),
                )
            })?;

            let job_handle: HANDLE = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if job_handle.is_null() {
                return Err(AppError::Internal(format!(
                    "CreateJobObjectW failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let job = WindowsJobObject { handle: job_handle };

            // Both limits must be in force before the first request is written.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            info.ProcessMemoryLimit = usize::try_from(memory_limit_bytes).unwrap_or(usize::MAX);

            let set_ok = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if set_ok == 0 {
                return Err(AppError::Internal(format!(
                    "cannot enforce worker memory and process-tree limits: {}",
                    std::io::Error::last_os_error()
                )));
            }

            let assign_ok =
                unsafe { AssignProcessToJobObject(job.handle, raw_child_handle as HANDLE) };
            if assign_ok == 0 {
                let err = std::io::Error::last_os_error();
                return Err(AppError::WorkerCrashed(format!(
                    "failed to assign worker pid {pid} to Windows Job Object: {err}"
                )));
            }

            Ok(Self {
                pid,
                job: Some(job),
                terminated: false,
            })
        }

        #[cfg(not(windows))]
        {
            let _ = memory_limit_bytes;
            Ok(Self {
                pid,
                terminated: false,
            })
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Forcefully terminate the entire worker process tree (including any grandchildren).
    pub fn terminate_tree(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;

        #[cfg(windows)]
        {
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            if let Some(ref job) = self.job {
                unsafe {
                    let _ = TerminateJobObject(job.handle, 1);
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            if self.pid > 0 {
                let pgid = self.pid as libc::pid_t;
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
    }

    /// Mark the child as cleanly exited so `Drop` does not signal a recycled PID.
    pub fn mark_exited(&mut self) {
        self.terminated = true;
    }

    /// Query current resident working set / RSS bytes for the worker process.
    pub fn query_rss_bytes(&self) -> Option<u64> {
        query_process_rss_bytes(self.pid)
    }
}

impl Drop for WorkerContainment {
    fn drop(&mut self) {
        if !self.terminated {
            self.terminate_tree();
        }
    }
}

/// Query a running process's resident memory (WorkingSetSize on Windows, RSS on Linux).
pub fn query_process_rss_bytes(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }

    #[cfg(windows)]
    {
        use std::mem::{size_of, zeroed};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
        };

        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { zeroed() };
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = unsafe { K32GetProcessMemoryInfo(handle, &mut counters, counters.cb) };
        unsafe {
            CloseHandle(handle);
        }
        if ok != 0 {
            Some(counters.WorkingSetSize as u64)
        } else {
            None
        }
    }

    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size <= 0 {
            return None;
        }
        resident_pages.checked_mul(page_size as u64)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_ring_buffer_strictly_caps_at_limit() {
        let buf = StderrRingBuffer::new(16);
        buf.push_bytes(b"0123456789");
        assert_eq!(buf.snapshot_lossy(), "0123456789");

        buf.push_bytes(b"abcdefghij");
        assert_eq!(buf.len(), 16);
        assert_eq!(buf.snapshot_lossy(), "456789abcdefghij");

        // Single push larger than cap keeps only the last `cap` bytes.
        buf.push_bytes(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        assert_eq!(buf.len(), 16);
        assert_eq!(buf.snapshot_lossy(), "KLMNOPQRSTUVWXYZ");
    }

    #[test]
    fn query_current_process_rss_returns_nonzero() {
        let rss = query_process_rss_bytes(std::process::id());
        assert!(
            rss.unwrap_or(0) > 0,
            "current process RSS should be measurable on Windows and Linux"
        );
    }
}
