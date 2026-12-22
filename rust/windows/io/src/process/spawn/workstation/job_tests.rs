//! Native job lifetime proof using suspended copies of the test executable.
//! No child thread runs and no desktop or service settings are changed.

use super::*;
use windows::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{CreateProcessW, EXTENDED_STARTUPINFO_PRESENT},
};

struct Suspended(OwnedHandle);

impl Drop for Suspended {
    fn drop(&mut self) {
        // SAFETY: this test created the suspended process itself and owns
        // the original handle. The primary thread has never been resumed.
        unsafe {
            if WaitForSingleObject(raw(&self.0), 0) == WAIT_TIMEOUT {
                let _ = TerminateProcess(raw(&self.0), 0);
                let _ = WaitForSingleObject(raw(&self.0), 5000);
            }
        }
    }
}

fn pending_copy(job: &ApplicationJob) -> Result<Suspended> {
    let exe = wide(std::env::current_exe()?.as_os_str())?;
    let mut info = PROCESS_INFORMATION::default();
    job.with_startup(|startup| {
        // SAFETY: the path and job attribute list live across creation.
        // No command, alternate token or inherited handle is supplied.
        unsafe {
            CreateProcessW(
                PCWSTR(exe.as_ptr()),
                None,
                None,
                None,
                false,
                CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
                None,
                PCWSTR::null(),
                startup,
                &mut info,
            )?;
        }
        Ok(())
    })?;
    let child = Suspended(owned(info.hProcess));
    drop(owned(info.hThread));
    let mut assigned = BOOL::default();
    // SAFETY: both owned handles and the output are live.
    unsafe { IsProcessInJob(raw(&child.0), Some(raw(&job.0)), &mut assigned)? };
    ensure!(assigned.as_bool(), "missing pending application job");
    Ok(child)
}

#[test]
#[ignore = "Windows local process lifetime check, creates two suspended test copies"]
fn dropping_a_pending_job_discards_only_its_own_suspended_copy() -> Result<()> {
    let committed = ApplicationJob::new()?;
    let first = pending_copy(&committed)?;
    committed.preserve()?;
    drop(committed);
    let pending = ApplicationJob::new()?;
    let second = pending_copy(&pending)?;
    drop(pending);
    // SAFETY: the test owns both process handles and performs bounded waits.
    unsafe {
        assert_eq!(WaitForSingleObject(raw(&second.0), 5000), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(raw(&first.0), 0), WAIT_TIMEOUT);
    }
    Ok(())
}
