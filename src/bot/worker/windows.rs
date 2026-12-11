use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use anyhow::{Context, Result, bail, ensure};
use tokio::process::{Child, Command};
use windows::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, HANDLE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        },
    },
};

pub(in crate::bot) struct ProcessJob(OwnedHandle);

pub(in crate::bot) fn spawn_tree(command: &mut Command) -> Result<(Child, ProcessJob)> {
    // Start the process suspended so even a fast launcher cannot create children before assignment.
    let job = ProcessJob(unsafe { OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0) });
    job.kill_on_close(true)?;
    let child = command
        .creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0)
        .spawn()?;
    let process = child.raw_handle().context("本机 CLI 进程缺少句柄")?;
    unsafe { AssignProcessToJobObject(job.handle(), HANDLE(process)) }
        .context("无法将本机 CLI 进程加入受控任务")?;
    resume_main_thread(child.id().context("本机 CLI 进程缺少 ID")?)?;
    Ok((child, job))
}

impl ProcessJob {
    fn handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn kill_on_close(&self, enabled: bool) -> Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        if enabled {
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        unsafe {
            SetInformationJobObject(
                self.handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            )
        }
        .context("无法配置本机任务进程组")?;
        Ok(())
    }

    pub(in crate::bot) fn finish(self) {
        let _ = self.kill_on_close(false);
    }

    pub(in crate::bot) fn stop(&mut self) -> bool {
        unsafe { TerminateJobObject(self.handle(), 1) }.is_ok()
    }
}

fn resume_main_thread(process: u32) -> Result<()> {
    let snapshot =
        unsafe { OwnedHandle::from_raw_handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?.0) };
    let snapshot_handle = HANDLE(snapshot.as_raw_handle());
    let mut thread = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut next = unsafe { Thread32First(snapshot_handle, &mut thread) };
    while next.is_ok() {
        if thread.th32OwnerProcessID == process {
            let handle = unsafe {
                OwnedHandle::from_raw_handle(
                    OpenThread(THREAD_SUSPEND_RESUME, false, thread.th32ThreadID)?.0,
                )
            };
            let count = unsafe { ResumeThread(HANDLE(handle.as_raw_handle())) };
            ensure!(count == 1, "无法恢复本机 CLI 的主线程");
            return Ok(());
        }
        next = unsafe { Thread32Next(snapshot_handle, &mut thread) };
    }
    let error = next.unwrap_err();
    if error.code() != ERROR_NO_MORE_FILES.to_hresult() {
        return Err(error).context("枚举本机 CLI 线程失败");
    }
    bail!("找不到本机 CLI 的主线程");
}
