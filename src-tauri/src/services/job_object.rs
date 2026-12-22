use std::mem::{size_of, zeroed};
use std::os::windows::io::AsRawHandle;
use std::process::Child;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

/// `KILL_ON_JOB_CLOSE` 作业对象守卫：句柄关闭时内核终止作业内全部进程。
///
/// 用于把 `cmd.exe` 及其派生的 `mvn` / `java` / `git` 等子进程作为一棵进程树统一管理。
/// 超时或取消时调用 [`JobObject::terminate`]，或直接 drop 守卫触发整树终止，
/// 避免只杀主进程后残留孤儿进程与阻塞中的管道读取线程。
pub struct JobObject {
    handle: HANDLE,
}

// HANDLE 是内核对象句柄，本身可跨线程使用；并发访问由调用方通过锁或单线程约束保证。
unsafe impl Send for JobObject {}

impl JobObject {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(format!(
                    "CreateJobObjectW failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let success = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if success == 0 {
                let error = std::io::Error::last_os_error();
                CloseHandle(handle);
                return Err(format!("SetInformationJobObject failed: {}", error));
            }
            Ok(Self { handle })
        }
    }

    pub fn assign(&self, process_handle: HANDLE) -> Result<(), String> {
        let success = unsafe { AssignProcessToJobObject(self.handle, process_handle) };
        if success == 0 {
            Err(format!(
                "AssignProcessToJobObject failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }

    pub fn assign_child(&self, child: &Child) -> Result<(), String> {
        self.assign(child.as_raw_handle() as HANDLE)
    }

    pub fn terminate(&self, exit_code: u32) -> Result<(), String> {
        let success = unsafe { TerminateJobObject(self.handle, exit_code) };
        if success == 0 {
            Err(format!(
                "TerminateJobObject failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }

    /// 创建 Job 并把刚 spawn 的子进程挂入。
    /// 任一步失败都返回 None，由调用方退化为仅终止主进程的兜底路径。
    pub fn attach_child(child: &Child) -> Option<Self> {
        let job = Self::new().ok()?;
        job.assign_child(child).ok()?;
        Some(job)
    }
}

impl Drop for JobObject {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}
