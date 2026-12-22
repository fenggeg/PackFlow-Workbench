use crate::error::{to_user_error, AppResult};
use crate::models::build::{BuildFinishedEvent, BuildLogEvent, StartBuildPayload};
use crate::services::app_logger;
use crate::services::process_utils::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
use encoding_rs::GBK;
use std::collections::{HashMap, HashSet};
use std::mem::{size_of, zeroed};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;
use tauri::{Emitter, Manager, Window};
use uuid::Uuid;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

pub const DEFAULT_MAX_CONCURRENT_BUILDS: usize = 2;

#[derive(Default, Clone)]
pub struct BuildProcessState {
    processes: Arc<Mutex<HashMap<String, u32>>>,
    job_handles: Arc<Mutex<HashMap<String, isize>>>,
    log_paths: Arc<Mutex<HashMap<String, PathBuf>>>,
    cancelled_builds: Arc<Mutex<HashSet<String>>>,
    max_concurrent: Arc<Mutex<Option<usize>>>,
}

impl BuildProcessState {
    pub fn set_max_concurrent(&self, max: Option<usize>) {
        if let Ok(mut guard) = self.max_concurrent.lock() {
            *guard = max;
        }
    }

    pub fn running_count(&self) -> usize {
        self.processes
            .lock()
            .map(|guard| guard.len())
            .unwrap_or(0)
    }

    pub fn get_max_concurrent(&self) -> usize {
        self.max_concurrent
            .lock()
            .map(|guard| guard.unwrap_or(DEFAULT_MAX_CONCURRENT_BUILDS))
            .unwrap_or(DEFAULT_MAX_CONCURRENT_BUILDS)
    }

    pub fn terminate_all(&self) {
        let build_ids: Vec<String> = self
            .processes
            .lock()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default();
        for build_id in &build_ids {
            let pid = self
                .processes
                .lock()
                .ok()
                .and_then(|guard| guard.get(build_id).copied());
            let job_handle = self
                .job_handles
                .lock()
                .ok()
                .and_then(|mut guard| guard.remove(build_id).map(|h| h as HANDLE));
            if let Some(pid) = pid {
                if let Some(job_handle) = job_handle {
                    let _ = terminate_job(job_handle);
                    close_handle(job_handle);
                }
                let _ = kill_process_tree(pid);
            }
        }
        if let Ok(mut processes) = self.processes.lock() {
            processes.clear();
        }
        if let Ok(mut job_handles) = self.job_handles.lock() {
            for (_, handle) in job_handles.drain() {
                close_handle(handle as HANDLE);
            }
        }
        if let Ok(mut log_paths) = self.log_paths.lock() {
            log_paths.clear();
        }
    }
}

pub fn start_build(
    window: Window,
    state: tauri::State<'_, BuildProcessState>,
    payload: StartBuildPayload,
) -> AppResult<String> {
    if payload.command.trim().is_empty() {
        return Err(to_user_error("构建命令不能为空。"));
    }

    let max_concurrent = state
        .max_concurrent
        .lock()
        .map(|guard| guard.unwrap_or(DEFAULT_MAX_CONCURRENT_BUILDS))
        .unwrap_or(DEFAULT_MAX_CONCURRENT_BUILDS);

    let build_id = Uuid::new_v4().to_string();
    // 日志路径在预约占位前计算：它可能因磁盘/权限问题失败，
    // 若发生在占位之后，PID=0 的占位将永久占据并发名额且无法被清理。
    let app = window.app_handle().clone();
    let build_log_path = app_logger::build_log_path(&app, &build_id)?;

    // 先在锁内预约一个占位，避免并发 start_build 同时通过数量检查
    {
        let mut processes = state
            .processes
            .lock()
            .map_err(|_| to_user_error("构建进程状态被占用，请稍后重试。"))?;
        if processes.len() >= max_concurrent {
            return Err(to_user_error(format!(
                "当前已有 {} 个构建任务在运行，最大并发数为 {}，请等待完成后再试。",
                processes.len(),
                max_concurrent
            )));
        }
        // 占位 PID 0，spawn 成功后覆盖为真实 PID
        processes.insert(build_id.clone(), 0);
    }

    app_logger::log_info(
        &app,
        "build.start",
        format!(
            "build_id={}, project_root={}, module_path={}, module_artifact_id={}, java_home={}, maven_home={}, use_maven_wrapper={}, command={}, build_log={}",
            build_id,
            payload.project_root,
            if payload.module_path.is_empty() {
                "<all>"
            } else {
                payload.module_path.as_str()
            },
            payload.module_artifact_id.as_deref().unwrap_or("<empty>"),
            payload.java_home.as_deref().unwrap_or("<empty>"),
            payload.maven_home.as_deref().unwrap_or("<empty>"),
            payload.use_maven_wrapper,
            payload.command,
            build_log_path.to_string_lossy()
        ),
    );
    app_logger::append_build_line(&build_log_path, "system", format!("build_id={}", build_id));
    app_logger::append_build_line(
        &build_log_path,
        "system",
        format!("project_root={}", payload.project_root),
    );
    app_logger::append_build_line(
        &build_log_path,
        "system",
        format!("module_path={}", payload.module_path),
    );
    app_logger::append_build_line(
        &build_log_path,
        "system",
        format!(
            "java_home={}",
            payload.java_home.as_deref().unwrap_or("<empty>")
        ),
    );
    app_logger::append_build_line(
        &build_log_path,
        "system",
        format!(
            "maven_home={}",
            payload.maven_home.as_deref().unwrap_or("<empty>")
        ),
    );
    app_logger::append_build_line(
        &build_log_path,
        "system",
        format!("command={}", payload.command),
    );

    let release_reservation = |state: &BuildProcessState| {
        if let Ok(mut processes) = state.processes.lock() {
            processes.remove(&build_id);
        }
        if let Ok(mut job_handles) = state.job_handles.lock() {
            if let Some(job_handle) = job_handles.remove(&build_id) {
                close_handle(job_handle as HANDLE);
            }
        }
        if let Ok(mut log_paths) = state.log_paths.lock() {
            log_paths.remove(&build_id);
        }
    };

    let mut command = Command::new("cmd");
    command
        // 必须用 raw_arg 传完整命令行：std 的 args 会按 CRT 规则转义引号，
        // 而 cmd.exe 不认反斜杠转义，含引号的命令会在 /C 解析时被撕碎。
        // /S 配合外层双引号让 cmd 精确去掉最外层引号并保留命令内所有引号。
        .raw_arg(format!("/S /C \"{}\"", payload.command))
        .current_dir(&payload.project_root)
        // 先以挂起态创建：加入 Job 后再恢复运行，保证 cmd 派生的 mvn/java
        // 全部落在同一个 Job 内，避免「先派生后入 Job」的竞态留下孤儿进程
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(java_home) = payload.java_home.as_deref() {
        command.env("JAVA_HOME", java_home);
    }

    let mut child = command.spawn().map_err(|error| {
        app_logger::log_error(
            &app,
            "build.spawn.failed",
            format!("build_id={}, error={}", build_id, error),
        );
        app_logger::append_build_line(
            &build_log_path,
            "system",
            format!("无法启动构建进程：{}", error),
        );
        release_reservation(&state);
        to_user_error(format!("无法启动构建进程：{}", error))
    })?;
    let pid = child.id();
    let job_handle = match create_kill_on_close_job().and_then(|handle| {
        assign_process_to_job(handle, child.as_raw_handle() as HANDLE).map(|_| handle)
    }) {
        Ok(handle) => Some(handle),
        Err(error) => {
            app_logger::log_warn(
                &app,
                "build.job.assign.failed",
                format!("build_id={}, pid={}, error={}", build_id, pid, error),
            );
            app_logger::append_build_line(
                &build_log_path,
                "system",
                format!(
                    "构建进程 Job 管理启用失败，停止操作将使用备用方式：{}",
                    error
                ),
            );
            None
        }
    };
    // 恢复挂起的主线程：必须在加入 Job 之后执行，否则子进程会先于 Job 分配跑起来
    if let Err(error) = resume_process(child.as_raw_handle() as HANDLE) {
        let _ = child.kill();
        let _ = child.wait();
        if let Some(handle) = job_handle {
            close_handle(handle);
        }
        app_logger::log_error(
            &app,
            "build.resume.failed",
            format!("build_id={}, pid={}, error={}", build_id, pid, error),
        );
        app_logger::append_build_line(
            &build_log_path,
            "system",
            format!("无法恢复构建进程运行：{}", error),
        );
        release_reservation(&state);
        return Err(to_user_error(format!("无法恢复构建进程运行：{}", error)));
    }
    app_logger::log_info(
        &app,
        "build.spawn.success",
        format!(
            "build_id={}, pid={}, job={}",
            build_id,
            pid,
            if job_handle.is_some() {
                "enabled"
            } else {
                "disabled"
            }
        ),
    );
    app_logger::append_build_line(&build_log_path, "system", format!("pid={}", pid));

    if let Err(error) = state.processes.lock().map(|mut guard| {
        guard.insert(build_id.clone(), pid);
    }) {
        // 无法登记则杀掉子进程，避免孤儿进程
        let job = job_handle.map(|handle| handle as HANDLE);
        let _ = kill_build_process(pid, job);
        if let Some(job_handle) = job_handle {
            close_handle(job_handle);
        }
        release_reservation(&state);
        return Err(to_user_error(format!(
            "构建进程状态被占用，请稍后重试：{}",
            error
        )));
    }
    if let Some(job_handle) = job_handle {
        if let Err(error) = state.job_handles.lock().map(|mut guard| {
            guard.insert(build_id.clone(), job_handle as isize);
        }) {
            let _ = kill_build_process(pid, Some(job_handle));
            close_handle(job_handle);
            release_reservation(&state);
            return Err(to_user_error(format!(
                "构建进程状态被占用，请稍后重试：{}",
                error
            )));
        }
    }
    if let Err(error) = state.log_paths.lock().map(|mut guard| {
        guard.insert(build_id.clone(), build_log_path.clone());
    }) {
        let job = state
            .job_handles
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(&build_id).map(|h| h as HANDLE));
        let _ = kill_build_process(pid, job);
        if let Some(job_handle) = job {
            close_handle(job_handle);
        }
        release_reservation(&state);
        return Err(to_user_error(format!(
            "构建日志状态被占用，请稍后重试：{}",
            error
        )));
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let window_for_stdout = window.clone();
    let stdout_build_id = build_id.clone();
    let stdout_log_path = build_log_path.clone();
    if let Some(stdout) = stdout {
        thread::spawn(move || {
            emit_reader(
                window_for_stdout,
                stdout_build_id,
                "stdout",
                stdout,
                stdout_log_path,
            )
        });
    }

    let window_for_stderr = window.clone();
    let stderr_build_id = build_id.clone();
    let stderr_log_path = build_log_path.clone();
    if let Some(stderr) = stderr {
        thread::spawn(move || {
            emit_reader(
                window_for_stderr,
                stderr_build_id,
                "stderr",
                stderr,
                stderr_log_path,
            )
        });
    }

    let window_for_wait = window.clone();
    let wait_build_id = build_id.clone();
    let wait_app = app.clone();
    let wait_log_path = build_log_path.clone();
    let wait_processes = state.processes.clone();
    let wait_job_handles = state.job_handles.clone();
    let wait_log_paths = state.log_paths.clone();
    let wait_cancelled_builds = state.cancelled_builds.clone();
    let started_at = Instant::now();
    thread::spawn(move || {
        let wait_result = child.wait();
        let was_cancelled = wait_cancelled_builds
            .lock()
            .map(|mut cancelled_builds| cancelled_builds.remove(&wait_build_id))
            .unwrap_or(false);
        let status = if was_cancelled {
            "CANCELLED"
        } else {
            match wait_result {
                Ok(exit_status) if exit_status.success() => "SUCCESS",
                Ok(exit_status) => {
                    app_logger::append_build_line(
                        &wait_log_path,
                        "system",
                        format!("进程退出码：{}", exit_status),
                    );
                    "FAILED"
                }
                Err(error) => {
                    app_logger::append_build_line(
                        &wait_log_path,
                        "system",
                        format!("等待构建进程失败：{}", error),
                    );
                    "FAILED"
                }
            }
        };
        let duration_ms = started_at.elapsed().as_millis();
        app_logger::append_build_line(
            &wait_log_path,
            "system",
            format!("构建结束：status={}, duration_ms={}", status, duration_ms),
        );
        app_logger::log_info(
            &wait_app,
            "build.finished",
            format!(
                "build_id={}, status={}, duration_ms={}, build_log={}",
                wait_build_id,
                status,
                duration_ms,
                wait_log_path.to_string_lossy()
            ),
        );
        if let Ok(mut processes) = wait_processes.lock() {
            processes.remove(&wait_build_id);
        }
        if let Ok(mut job_handles) = wait_job_handles.lock() {
            if let Some(job_handle) = job_handles.remove(&wait_build_id) {
                close_handle(job_handle as HANDLE);
            }
        }
        if let Ok(mut log_paths) = wait_log_paths.lock() {
            log_paths.remove(&wait_build_id);
        }
        // 日志文件路径随结束事件回传，前端写进历史记录以便日后回看
        let finished_log_path = wait_log_path.to_string_lossy().to_string();
        let _ = window_for_wait.emit(
            "build-finished",
            BuildFinishedEvent {
                build_id: wait_build_id,
                status: status.to_string(),
                duration_ms,
                log_path: Some(finished_log_path),
            },
        );
    });

    let _ = window.emit(
        "build-log",
        BuildLogEvent {
            build_id: build_id.clone(),
            stream: "system".to_string(),
            line: format!(
                "启动构建：{}（日志文件：{}）",
                payload.command,
                build_log_path.to_string_lossy()
            ),
        },
    );

    Ok(build_id)
}

pub fn cancel_build(
    window: Window,
    state: tauri::State<'_, BuildProcessState>,
    build_id: &str,
) -> AppResult<()> {
    cancel_build_by_id(&window, &state, build_id)
}

fn cancel_build_by_id(
    window: &Window,
    state: &tauri::State<'_, BuildProcessState>,
    build_id: &str,
) -> AppResult<()> {
    let app = window.app_handle().clone();
    app_logger::log_info(&app, "build.cancel.start", format!("build_id={}", build_id));

    // 从 map 中取出 job handle，避免 wait 线程 CloseHandle 后本线程仍使用旧值
    let job_handle = state
        .job_handles
        .lock()
        .map_err(|_| to_user_error("构建进程状态被占用，请稍后重试。"))?
        .remove(build_id);

    let pid = {
        let processes = state
            .processes
            .lock()
            .map_err(|_| to_user_error("构建进程状态被占用，请稍后重试。"))?;
        match processes.get(build_id).copied() {
            // 占位 PID 0 表示尚未 spawn 完成
            Some(0) => None,
            Some(pid) => Some(pid),
            None => None,
        }
    };
    let log_path = state
        .log_paths
        .lock()
        .map_err(|_| to_user_error("构建日志状态被占用，请稍后重试。"))?
        .get(build_id)
        .cloned();

    // 若 job handle 已取出但进程仍在登记中，需在失败路径关闭
    let close_job_on_failure = |handle: Option<isize>| {
        if let Some(h) = handle {
            close_handle(h as HANDLE);
        }
    };

    if let Some(pid) = pid {
        if let Some(log_path) = log_path.as_deref() {
            app_logger::append_build_line(log_path, "system", "用户取消构建");
        }
        let _ = window.emit(
            "build-log",
            BuildLogEvent {
                build_id: build_id.to_string(),
                stream: "system".to_string(),
                line: format!("后端收到停止请求，pid={}", pid),
            },
        );
        if let Ok(mut cancelled_builds) = state.cancelled_builds.lock() {
            cancelled_builds.insert(build_id.to_string());
        }
        let kill_build_id = build_id.to_string();
        let kill_window = window.clone();
        let kill_app = app.clone();
        let kill_processes = state.processes.clone();
        let kill_job_handles = state.job_handles.clone();
        let kill_log_paths = state.log_paths.clone();
        let kill_cancelled_builds = state.cancelled_builds.clone();
        thread::spawn(move || {
            let job = job_handle.map(|handle| handle as HANDLE);
            let kill_output = kill_build_process(pid, job);
            match kill_output {
                Ok(output) if is_process_gone(pid) => {
                    // terminate_job 已执行，关闭句柄避免泄漏；wait 线程从 map 中已拿不到它
                    if let Some(job) = job {
                        close_handle(job);
                    }
                    let message = "构建进程已停止。";
                    if let Some(log_path) = log_path.as_deref() {
                        app_logger::append_build_line(log_path, "system", message);
                    }
                    let _ = kill_window.emit(
                        "build-log",
                        BuildLogEvent {
                            build_id: kill_build_id.clone(),
                            stream: "system".to_string(),
                            line: message.to_string(),
                        },
                    );
                    if let Ok(mut processes) = kill_processes.lock() {
                        processes.remove(&kill_build_id);
                    }
                    if let Ok(mut log_paths) = kill_log_paths.lock() {
                        log_paths.remove(&kill_build_id);
                    }
                    app_logger::log_warn(
                        &kill_app,
                        "build.cancelled",
                        format!(
                            "build_id={}, pid={}, output={}",
                            kill_build_id,
                            pid,
                            output.trim()
                        ),
                    );
                    // build-finished 由 wait 线程统一发出；cancelled 标记由 wait 线程消费
                    let _ = kill_cancelled_builds;
                }
                Ok(output) => {
                    if let Ok(mut cancelled_builds) = kill_cancelled_builds.lock() {
                        cancelled_builds.remove(&kill_build_id);
                    }
                    // 杀进程失败：进程树仍在运行。句柄放回 map 让 wait 线程
                    // 在进程自然退出后回收；不能在这里关闭 —— KILL_ON_JOB_CLOSE
                    // 会把整棵树杀掉，与「停止失败」的提示自相矛盾。
                    if let Some(job) = job {
                        if let Ok(mut job_handles) = kill_job_handles.lock() {
                            job_handles.insert(kill_build_id.clone(), job as isize);
                        }
                    }
                    let message =
                        "停止构建失败：进程仍在运行，请稍后重试或手动结束 Maven/Java 进程。";
                    if let Some(log_path) = log_path.as_deref() {
                        app_logger::append_build_line(log_path, "system", message);
                    }
                    let _ = kill_window.emit(
                        "build-log",
                        BuildLogEvent {
                            build_id: kill_build_id.clone(),
                            stream: "system".to_string(),
                            line: message.to_string(),
                        },
                    );
                    app_logger::log_error(
                        &kill_app,
                        "build.cancel.still.running",
                        format!(
                            "build_id={}, pid={}, output={}",
                            kill_build_id,
                            pid,
                            output.trim()
                        ),
                    );
                }
                Err(error) => {
                    if let Ok(mut cancelled_builds) = kill_cancelled_builds.lock() {
                        cancelled_builds.remove(&kill_build_id);
                    }
                    // 同上：失败时句柄放回 map 交给 wait 线程回收，而不是借
                    // KILL_ON_JOB_CLOSE 关闭杀树
                    if let Some(job) = job {
                        if let Ok(mut job_handles) = kill_job_handles.lock() {
                            job_handles.insert(kill_build_id.clone(), job as isize);
                        }
                    }
                    let message = "停止构建失败，请稍后重试或手动结束 Maven/Java 进程。";
                    if let Some(log_path) = log_path.as_deref() {
                        app_logger::append_build_line(log_path, "system", message);
                    }
                    let _ = kill_window.emit(
                        "build-log",
                        BuildLogEvent {
                            build_id: kill_build_id.clone(),
                            stream: "system".to_string(),
                            line: message.to_string(),
                        },
                    );
                    app_logger::log_error(
                        &kill_app,
                        "build.cancel.kill.failed",
                        format!("build_id={}, pid={}, error={}", kill_build_id, pid, error),
                    );
                }
            }
        });
    } else if job_handle.is_some() {
        // 进程已启动但还没登记到 processes（启动瞬间的竞态）。
        // 关闭 job handle 会通过 KILL_ON_JOB_CLOSE 终止进程树，
        // 同时必须打上 cancelled 标记，否则 wait 线程会把它误报成 FAILED。
        close_job_on_failure(job_handle);
        if let Ok(mut cancelled_builds) = state.cancelled_builds.lock() {
            cancelled_builds.insert(build_id.to_string());
        }
        app_logger::log_warn(
            &app,
            "build.cancel.pending",
            format!("build_id={}", build_id),
        );
        let _ = window.emit(
            "build-log",
            BuildLogEvent {
                build_id: build_id.to_string(),
                stream: "system".to_string(),
                line: "构建进程刚启动，已通过任务对象请求终止进程树。".to_string(),
            },
        );
    } else {
        close_job_on_failure(job_handle);
        app_logger::log_warn(
            &app,
            "build.cancel.not_found",
            format!("build_id={}", build_id),
        );
        let _ = window.emit(
            "build-log",
            BuildLogEvent {
                build_id: build_id.to_string(),
                stream: "system".to_string(),
                line: "停止构建失败：未找到运行中的构建进程。".to_string(),
            },
        );
    }

    Ok(())
}

fn create_kill_on_close_job() -> Result<HANDLE, String> {
    unsafe {
        let job_handle = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job_handle.is_null() {
            return Err(format!(
                "CreateJobObjectW failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let success = SetInformationJobObject(
            job_handle,
            JobObjectExtendedLimitInformation,
            &mut info as *mut _ as *mut _,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if success == 0 {
            let error = std::io::Error::last_os_error();
            CloseHandle(job_handle);
            return Err(format!("SetInformationJobObject failed: {}", error));
        }

        Ok(job_handle)
    }
}

fn assign_process_to_job(job_handle: HANDLE, process_handle: HANDLE) -> Result<(), String> {
    unsafe {
        let success = AssignProcessToJobObject(job_handle, process_handle);
        if success == 0 {
            let error = std::io::Error::last_os_error();
            CloseHandle(job_handle);
            return Err(format!("AssignProcessToJobObject failed: {}", error));
        }
    }
    Ok(())
}

/// 恢复以 `CREATE_SUSPENDED` 启动的进程。
/// `std` 不暴露主线程句柄，这里通过 ntdll 的 `NtResumeProcess` 恢复进程内全部线程。
fn resume_process(process_handle: HANDLE) -> Result<(), String> {
    let module_name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    let symbol_name = b"NtResumeProcess\0";
    unsafe {
        let module = GetModuleHandleW(module_name.as_ptr());
        if module.is_null() {
            return Err(format!(
                "无法获取 ntdll.dll 模块句柄：{}",
                std::io::Error::last_os_error()
            ));
        }
        let Some(address) = GetProcAddress(module, symbol_name.as_ptr()) else {
            return Err("ntdll.dll 中未找到 NtResumeProcess".to_string());
        };
        let resume: unsafe extern "system" fn(HANDLE) -> i32 = std::mem::transmute(address);
        let status = resume(process_handle);
        if status < 0 {
            return Err(format!(
                "NtResumeProcess 失败（NTSTATUS=0x{:08X}）",
                status as u32
            ));
        }
    }
    Ok(())
}

fn terminate_job(job_handle: HANDLE) -> Result<String, String> {
    unsafe {
        let success = TerminateJobObject(job_handle, 1);
        if success == 0 {
            return Err(format!(
                "TerminateJobObject failed: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok("JobObject 已终止构建进程树。".to_string())
}

fn close_handle(handle: HANDLE) {
    unsafe {
        CloseHandle(handle);
    }
}

fn kill_build_process(pid: u32, job_handle: Option<HANDLE>) -> Result<String, String> {
    let mut messages = Vec::new();
    if let Some(job_handle) = job_handle {
        // Job 终止即代表整棵进程树死亡，是权威结论；
        // taskkill/PowerShell 只是补充清理，它们的失败不改变「已停止」的事实
        messages.push(terminate_job(job_handle)?);
        if let Ok(message) = kill_process_tree(pid) {
            messages.push(message);
        }
        return Ok(messages.join(" "));
    }
    messages.push(kill_process_tree(pid)?);
    Ok(messages.join(" "))
}

fn kill_process_tree(pid: u32) -> Result<String, String> {
    let script = format!(
        r#"
$ErrorActionPreference = 'SilentlyContinue'
$root = {pid}
$ids = New-Object 'System.Collections.Generic.List[int]'
function Add-Child([int]$parent) {{
  Get-CimInstance Win32_Process -Filter "ParentProcessId=$parent" | ForEach-Object {{
    $ids.Add([int]$_.ProcessId)
    Add-Child ([int]$_.ProcessId)
  }}
}}
Add-Child $root
$kill = @($ids.ToArray()) + $root | Select-Object -Unique
foreach ($id in $kill) {{
  Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
}}
$remaining = @()
foreach ($id in $kill) {{
  if (Get-Process -Id $id -ErrorAction SilentlyContinue) {{
    $remaining += $id
  }}
}}
'powershell killed=' + (($kill) -join ',') + '; remaining=' + (($remaining) -join ',')
if ($remaining.Count -gt 0) {{ exit 1 }}
"#
    );
    let powershell_output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let taskkill_output = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("无法执行 taskkill：{}", error))?;
    let taskkill_text = command_output_text(&taskkill_output);

    match powershell_output {
        Ok(output) => {
            let powershell_text = command_output_text(&output);
            if is_process_gone(pid) || is_process_not_found(&taskkill_text) {
                Ok(format!(
                    "{} {}",
                    powershell_text.trim(),
                    taskkill_text.trim()
                ))
            } else {
                Err(format!(
                    "{} {}",
                    powershell_text.trim(),
                    taskkill_text.trim()
                ))
            }
        }
        Err(error) => {
            if is_process_gone(pid) || is_process_not_found(&taskkill_text) {
                Ok(format!(
                    "PowerShell 不可用：{}；{}",
                    error,
                    taskkill_text.trim()
                ))
            } else {
                Err(format!(
                    "PowerShell 不可用：{}；{}",
                    error,
                    taskkill_text.trim()
                ))
            }
        }
    }
}

fn command_output_text(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        decode_command_bytes(&output.stdout),
        decode_command_bytes(&output.stderr)
    )
}

fn decode_command_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    let decoded = std::str::from_utf8(bytes)
        .map(|text| text.to_string())
        .unwrap_or_else(|_| {
            let (text, _, _) = GBK.decode(bytes);
            text.into_owned()
        });

    decoded
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\r' | '\n' | '\t'))
        .collect()
}

fn is_process_gone(pid: u32) -> bool {
    // 用 PowerShell 查询更可靠，避免 tasklist 本地化输出中子串误匹配
    let script = format!(
        "if (Get-Process -Id {} -ErrorAction SilentlyContinue) {{ 'alive' }} else {{ 'gone' }}",
        pid
    );
    Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|output| command_output_text(&output).contains("gone"))
        .unwrap_or(false)
}

fn is_process_not_found(output: &str) -> bool {
    let normalized = output.to_ascii_lowercase();
    normalized.contains("not found")
        || normalized.contains("not running")
        || output.contains("没有找到")
        || output.contains("找不到")
}

/// 无换行超长输出（如 \r 进度刷新）的切分上限：避免单行在内存中无限累积
const MAX_LOG_LINE_BYTES: usize = 16 * 1024;

fn push_build_log_line(
    window: &Window,
    build_id: &str,
    stream: &str,
    log_path: &Path,
    bytes: &[u8],
) {
    let line = decode_log_line(bytes);
    app_logger::append_build_line(log_path, stream, &line);
    let _ = window.emit(
        "build-log",
        BuildLogEvent {
            build_id: build_id.to_string(),
            stream: stream.to_string(),
            line,
        },
    );
}

fn emit_reader<R: std::io::Read + Send + 'static>(
    window: Window,
    build_id: String,
    stream: &str,
    reader: R,
    log_path: PathBuf,
) {
    let stream = stream.to_string();
    let mut reader = reader;
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut last_was_cr = false;

    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let mut segment_start = 0;
                for index in 0..n {
                    let byte = chunk[index];
                    if byte == b'\n' && last_was_cr {
                        // CRLF：前一个 \r 已切行，跳过紧随其后的 \n 避免多出空行
                        last_was_cr = false;
                        segment_start = index + 1;
                        continue;
                    }
                    last_was_cr = false;
                    if byte == b'\n' || byte == b'\r' {
                        pending.extend_from_slice(&chunk[segment_start..index]);
                        segment_start = index + 1;
                        push_build_log_line(&window, &build_id, &stream, &log_path, &pending);
                        pending.clear();
                        last_was_cr = byte == b'\r';
                    }
                }
                pending.extend_from_slice(&chunk[segment_start..n]);
                // 没有换行的超长输出按上限主动切分，避免内存无界增长
                while pending.len() >= MAX_LOG_LINE_BYTES {
                    let line: Vec<u8> = pending.drain(..MAX_LOG_LINE_BYTES).collect();
                    push_build_log_line(&window, &build_id, &stream, &log_path, &line);
                }
            }
            Err(error) => {
                let message = format!("读取日志失败：{}", error);
                app_logger::append_build_line(&log_path, "system", &message);
                let _ = window.emit(
                    "build-log",
                    BuildLogEvent {
                        build_id: build_id.clone(),
                        stream: "system".to_string(),
                        line: message,
                    },
                );
                break;
            }
        }
    }
    if !pending.is_empty() {
        push_build_log_line(&window, &build_id, &stream, &log_path, &pending);
    }
}

fn decode_log_line(bytes: &[u8]) -> String {
    let mut line = bytes;
    while line
        .last()
        .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
    {
        line = &line[..line.len() - 1];
    }

    match String::from_utf8(line.to_vec()) {
        Ok(value) => value,
        Err(_) => {
            let (decoded, _, _) = GBK.decode(line);
            decoded.into_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspended_child_is_assigned_to_job_then_resumed() {
        let mut command = Command::new("cmd");
        command
            .args(["/C", "exit", "0"])
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = command.spawn().expect("spawn suspended cmd");
        let job = create_kill_on_close_job().expect("create job object");
        assign_process_to_job(job, child.as_raw_handle() as HANDLE).expect("assign to job");
        resume_process(child.as_raw_handle() as HANDLE).expect("resume suspended process");
        let status = child.wait().expect("wait child");
        assert!(status.success());
        close_handle(job);
    }
}
