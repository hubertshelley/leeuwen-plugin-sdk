//! One isolation group per plugin. Keep the leader unreaped until after
//! termination, so a recycled PID can never identify an unrelated process.
use std::process::{Child, Command};

pub(super) fn prepare(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Protocol traffic uses pipes, never a separate console window.
        cmd.creation_flags(0x08000000);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = cmd;
}

#[cfg(unix)]
pub(super) struct Tree(libc::pid_t);
#[cfg(unix)]
impl Tree {
    pub fn attach(child: &Child) -> std::io::Result<Self> {
        Ok(Self(child.id() as libc::pid_t))
    }
    pub fn terminate(&self) {
        // SAFETY: process_group(0) created a dedicated group led by this child.
        unsafe {
            libc::killpg(self.0, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
pub(super) struct Tree(std::os::windows::io::OwnedHandle);
#[cfg(windows)]
impl Tree {
    pub fn attach(child: &Child) -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: the new non-null handle is owned exactly once. Neither
        // handle escapes the call and both stay live through assignment.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(raw);
            if AssignProcessToJobObject(raw, child.as_raw_handle()) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(job))
        }
    }
    pub fn terminate(&self) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the job handle is still owned by self.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0.as_raw_handle(), 1);
        }
    }
}
