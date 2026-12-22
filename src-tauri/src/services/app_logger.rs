use crate::error::{to_user_error, AppResult};
use chrono::{Local, NaiveDate};
use once_cell::sync::Lazy;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;
use tauri::{AppHandle, Manager};

/// 构建日志保留数量默认值：与历史记录默认上限（100 条）对齐并留出余量
const DEFAULT_MAX_BUILD_LOGS: usize = 200;
/// 应用日志默认保留天数
const DEFAULT_APP_LOG_RETENTION_DAYS: i64 = 30;

static LAST_PRUNE_DATE: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

pub fn log_info(app: &AppHandle, action: &str, message: impl AsRef<str>) {
    append_app_line(app, "INFO", action, message.as_ref());
}

pub fn log_warn(app: &AppHandle, action: &str, message: impl AsRef<str>) {
    append_app_line(app, "WARN", action, message.as_ref());
}

pub fn log_error(app: &AppHandle, action: &str, message: impl AsRef<str>) {
    append_app_line(app, "ERROR", action, message.as_ref());
}

pub fn logs_dir(app: &AppHandle) -> AppResult<PathBuf> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|error| to_user_error(format!("无法获取应用数据目录：{}", error)))?
        .join("logs");
    fs::create_dir_all(&dir)
        .map_err(|error| to_user_error(format!("无法创建日志目录：{}", error)))?;
    prune_logs_once(app, &dir);
    Ok(dir)
}

/// 每天最多扫描一次日志目录并清理过期日志，避免每次写日志都遍历目录。
fn prune_logs_once(app: &AppHandle, dir: &Path) {
    let today = Local::now().format("%Y-%m-%d").to_string();
    {
        let mut last = LAST_PRUNE_DATE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if last.as_deref() == Some(today.as_str()) {
            return;
        }
        *last = Some(today.clone());
    }
    // 保留策略来自设置；数据库尚未就绪或读取失败时回退默认值
    let settings = app
        .try_state::<crate::repositories::storage::DatabasePool>()
        .map(|_| crate::repositories::settings_repo::load(app).unwrap_or_default())
        .unwrap_or_default();
    let retention_days = settings
        .log_retention_days
        .unwrap_or(DEFAULT_APP_LOG_RETENTION_DAYS as u32)
        .clamp(1, 3650) as i64;
    let build_limit = settings
        .build_log_limit
        .unwrap_or(DEFAULT_MAX_BUILD_LOGS as u32)
        .clamp(10, 2000) as usize;
    prune_logs(dir, &today, retention_days, build_limit);
}

/// 按指定（或默认）策略立即清理日志，供设置页「清理过期日志」调用，返回删除文件数量。
pub fn cleanup_logs_now(
    app: &AppHandle,
    retention_days: Option<u32>,
    build_log_limit: Option<u32>,
) -> AppResult<u32> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|error| to_user_error(format!("无法获取应用数据目录：{}", error)))?
        .join("logs");
    fs::create_dir_all(&dir)
        .map_err(|error| to_user_error(format!("无法创建日志目录：{}", error)))?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    let days = retention_days
        .unwrap_or(DEFAULT_APP_LOG_RETENTION_DAYS as u32)
        .clamp(1, 3650) as i64;
    let limit = build_log_limit
        .unwrap_or(DEFAULT_MAX_BUILD_LOGS as u32)
        .clamp(10, 2000) as usize;
    Ok(prune_logs(&dir, &today, days, limit))
}

fn prune_logs(dir: &Path, today: &str, retention_days: i64, build_log_limit: usize) -> u32 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0u32;
    let today_date = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok();
    let mut build_logs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if name.starts_with("build-") && name.ends_with(".log") {
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            build_logs.push((modified, path));
        } else if let Some(date_part) = name
            .strip_prefix("app-")
            .and_then(|rest| rest.strip_suffix(".log"))
        {
            let expired = match (NaiveDate::parse_from_str(date_part, "%Y-%m-%d").ok(), today_date) {
                (Some(log_date), Some(current)) => (current - log_date).num_days() > retention_days,
                _ => false,
            };
            if expired && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    // 只保留最近 build_log_limit 个构建日志
    build_logs.sort_by(|left, right| right.0.cmp(&left.0));
    for (_, path) in build_logs.into_iter().skip(build_log_limit) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn build_log_path(app: &AppHandle, build_id: &str) -> AppResult<PathBuf> {
    let timestamp = Local::now().format("%Y%m%d-%H%M%S");
    Ok(logs_dir(app)?.join(format!("build-{}-{}.log", timestamp, build_id)))
}

pub fn append_build_line(path: &Path, stream: &str, line: impl AsRef<str>) {
    let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let message = format!("[{}] [{}] {}\n", timestamp, stream, line.as_ref());
    let _ = append_line(path, &message);
}

fn append_app_line(app: &AppHandle, level: &str, action: &str, message: &str) {
    let Ok(dir) = logs_dir(app) else {
        return;
    };
    let date = Local::now().format("%Y-%m-%d");
    let path = dir.join(format!("app-{}.log", date));
    let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("[{}] [{}] [{}] {}\n", timestamp, level, action, message);
    let _ = append_line(&path, &line);
}

fn append_line(path: &Path, line: &str) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|error| to_user_error(format!("无法创建日志目录：{}", error)))?;
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| to_user_error(format!("无法打开日志文件：{}", error)))?;
    file.write_all(line.as_bytes())
        .map_err(|error| to_user_error(format!("无法写入日志文件：{}", error)))
}
