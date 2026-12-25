//! Starting a process inside a Job Object before it runs any code, so that no
//! child it starts right away can escape the job.

use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle, RawHandle},
};

use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::AssignProcessToJobObject,
        Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
    },
};

/// The creation flag that starts a process suspended.
pub(crate) const CREATE_SUSPENDED: u32 = windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

/// Puts `child`, started with [`CREATE_SUSPENDED`], into `job` and lets it run.
/// A child that cannot join or resume is ended.
pub(crate) fn join_and_resume(
    child: &mut tokio::process::Child,
    job: &OwnedHandle,
) -> io::Result<()> {
    let (Some(process), Some(pid)) = (child.raw_handle(), child.id()) else {
        return Err(io::Error::other("the suspended process has no handle"));
    };
    let joined = assign(job, process).and_then(|()| resume(pid));
    if joined.is_err() {
        let _ = child.start_kill();
    }
    joined
}

fn assign(job: &OwnedHandle, process: RawHandle) -> io::Result<()> {
    // SAFETY: both handles stay open for the duration of the call.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Resumes the only thread of the suspended process `pid`. The main thread
/// handle `CreateProcess` returns is not available through std.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: CreateToolhelp32Snapshot has no memory preconditions; failure is handled below.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the snapshot handle is fresh and owned by nothing else.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = THREADENTRY32 {
        dwSize: u32::try_from(size_of::<THREADENTRY32>()).map_err(io::Error::other)?,
        ..THREADENTRY32::default()
    };
    // SAFETY: `entry` is a live THREADENTRY32 with `dwSize` set, as the call requires.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            return resume_thread(entry.th32ThreadID);
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    }
    Err(io::Error::other("the suspended process has no thread"))
}

fn resume_thread(id: u32) -> io::Result<()> {
    // SAFETY: OpenThread has no memory preconditions; a null result is handled below.
    let raw = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, id) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenThread returned a fresh handle that nothing else owns.
    let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: the thread handle stays open for the duration of the call.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CREATE_SUSPENDED, join_and_resume};
    use std::{
        os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
        ptr,
    };
    use windows_sys::Win32::System::JobObjects::{CreateJobObjectW, IsProcessInJob};

    #[tokio::test]
    async fn a_suspended_child_runs_inside_the_job() -> anyhow::Result<()> {
        // SAFETY: null attributes and name create a new anonymous job.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        anyhow::ensure!(
            !raw.is_null(),
            "no job: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: CreateJobObjectW returned a fresh handle that nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut child = tokio::process::Command::new("cmd")
            .args(["/d", "/c", "exit 7"])
            .creation_flags(CREATE_SUSPENDED)
            .spawn()?;
        join_and_resume(&mut child, &job)?;
        let process = child
            .raw_handle()
            .ok_or_else(|| anyhow::anyhow!("no handle"))?;
        let mut inside = 0;
        // SAFETY: both handles are open and `inside` outlives the call.
        let checked = unsafe { IsProcessInJob(process, job.as_raw_handle(), &raw mut inside) };
        anyhow::ensure!(checked != 0 && inside != 0, "the child is not in the job");
        let status =
            tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await??;
        anyhow::ensure!(status.code() == Some(7), "the child did not run: {status}");
        Ok(())
    }
}
