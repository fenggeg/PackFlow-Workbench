use crate::error::{to_user_error, AppResult};
use crate::repositories::storage;
use crate::services::{app_logger, blocking};
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use tauri::AppHandle;

const SQLITE_HEADER: &[u8] = b"SQLite format 3";
// 在线备份 API 每步拷贝的页数与步进间隔：库很小（几 MB）时一步完成，
// 库较大时分批进行，避免长时间持有读锁阻塞其他命令。
const BACKUP_STEP_PAGES: i32 = 64;
const BACKUP_STEP_PACE: Duration = Duration::from_millis(5);

/// 备份本地数据库。
/// 使用 SQLite 在线备份 API 生成一致快照：即使有其他命令正在写库，
/// 拷贝的也是某一时刻的完整数据，不依赖 WAL checkpoint 是否成功。
#[tauri::command]
pub async fn backup_app_data(app: AppHandle, target_path: String) -> AppResult<String> {
    app_logger::log_info(
        &app,
        "data.backup.start",
        format!("target={}", target_path),
    );
    let task_app = app.clone();
    let result = blocking::run(move || {
        let connection = storage::open_database(&task_app)?;
        let target = PathBuf::from(&target_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| to_user_error(format!("无法创建备份目录：{}", error)))?;
        }
        {
            let mut dest = Connection::open(&target)
                .map_err(|error| to_user_error(format!("无法创建备份文件：{}", error)))?;
            let backup = Backup::new(&connection, &mut dest)
                .map_err(|error| to_user_error(format!("无法初始化数据库备份：{}", error)))?;
            backup
                .run_to_completion(BACKUP_STEP_PAGES, BACKUP_STEP_PACE, None)
                .map_err(|error| to_user_error(format!("无法写入备份文件：{}", error)))?;
        }
        Ok(target.to_string_lossy().to_string())
    })
    .await;
    match &result {
        Ok(path) => app_logger::log_info(&app, "data.backup.done", format!("path={}", path)),
        Err(error) => app_logger::log_error(&app, "data.backup.failed", format!("error={}", error)),
    }
    result
}

/// 从备份文件恢复本地数据库。
/// 先校验文件头与 SQLite 完整性，再用 SQLite 在线备份 API 写入当前数据库连接：
/// 不替换磁盘文件，避免与并发连接、-wal/-shm 残留互相踩踏；其他连接也能直接看到新数据。
#[tauri::command]
pub async fn restore_app_data(app: AppHandle, source_path: String) -> AppResult<()> {
    app_logger::log_info(
        &app,
        "data.restore.start",
        format!("source={}", source_path),
    );
    let task_app = app.clone();
    let result = blocking::run(move || {
        let source = PathBuf::from(&source_path);
        if !source.exists() {
            return Err(to_user_error(format!("备份文件不存在：{}", source_path)));
        }
        let mut header = [0u8; 16];
        {
            use std::io::Read;
            let mut file = fs::File::open(&source)
                .map_err(|error| to_user_error(format!("无法打开备份文件：{}", error)))?;
            let read = file
                .read(&mut header)
                .map_err(|error| to_user_error(format!("无法读取备份文件：{}", error)))?;
            if read < SQLITE_HEADER.len() || &header[..SQLITE_HEADER.len()] != SQLITE_HEADER {
                return Err(to_user_error("所选文件不是有效的 SQLite 备份，已取消恢复。".to_string()));
            }
        }

        // 只校验文件头还不够：截断/损坏的库同样满足魔数，必须跑完整性检查
        let source_connection = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| to_user_error(format!("无法打开备份文件：{}", error)))?;
        let integrity: String = source_connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(|error| to_user_error(format!("备份文件完整性检查失败，已取消恢复：{}", error)))?;
        if integrity != "ok" {
            return Err(to_user_error(format!(
                "备份文件已损坏（完整性检查未通过：{}），已取消恢复。",
                integrity
            )));
        }

        // 通过在线备份 API 覆盖当前数据库：SQLite 内部负责加锁与 WAL 一致性，
        // 不会出现「删 WAL 与替换文件之间被并发连接重建」的竞态
        let mut destination = storage::open_database(&task_app)?;
        {
            let backup = Backup::new(&source_connection, &mut destination)
                .map_err(|error| to_user_error(format!("无法初始化数据库恢复：{}", error)))?;
            backup
                .run_to_completion(BACKUP_STEP_PAGES, BACKUP_STEP_PACE, None)
                .map_err(|error| to_user_error(format!("无法写入恢复数据：{}", error)))?;
        }
        // 让连接池重新检查 schema
        storage::reset_schema_state(&task_app);
        Ok(())
    })
    .await;
    match &result {
        Ok(()) => app_logger::log_info(&app, "data.restore.done", String::new()),
        Err(error) => app_logger::log_error(&app, "data.restore.failed", format!("error={}", error)),
    }
    result
}

/// 导出诊断包：把前端组装好的环境/命令/日志文本写入用户指定位置，
/// 让用户或开发者能自助排查，而不必手工去应用数据目录翻日志。
#[tauri::command]
pub async fn export_diagnostics(
    app: AppHandle,
    target_path: String,
    content: String,
) -> AppResult<String> {
    app_logger::log_info(
        &app,
        "data.diagnostics.start",
        format!("target={}, size={}", target_path, content.len()),
    );
    let result = blocking::run(move || {
        let target = PathBuf::from(&target_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| to_user_error(format!("无法创建导出目录：{}", error)))?;
        }
        fs::write(&target, content)
            .map_err(|error| to_user_error(format!("无法写入诊断包：{}", error)))?;
        Ok(target.to_string_lossy().to_string())
    })
    .await;
    match &result {
        Ok(path) => app_logger::log_info(&app, "data.diagnostics.done", format!("path={}", path)),
        Err(error) => {
            app_logger::log_error(&app, "data.diagnostics.failed", format!("error={}", error))
        }
    }
    result
}

/// 读取本地文本文件内容（导入模板 JSON、回看历史构建日志等场景）。
/// 限制单次读取大小，避免误选超大文件把内存打满；按 UTF-8 容错解码，
/// 兼容 Maven 在中文 Windows 下产生的 GBK 输出。
#[tauri::command]
pub async fn read_text_file(
    app: AppHandle,
    path: String,
    max_bytes: Option<u64>,
) -> AppResult<String> {
    let limit = max_bytes.unwrap_or(8 * 1024 * 1024).min(32 * 1024 * 1024);
    app_logger::log_info(
        &app,
        "data.read_text.start",
        format!("path={}, limit={}", path, limit),
    );
    let read_path = path.clone();
    let result = blocking::run(move || {
        let target = PathBuf::from(&read_path);
        if !target.is_file() {
            return Err(to_user_error(format!("文件不存在：{}", read_path)));
        }
        let metadata = fs::metadata(&target)
            .map_err(|error| to_user_error(format!("无法读取文件信息：{}", error)))?;
        if metadata.len() > limit {
            return Err(to_user_error(format!(
                "文件过大（约 {} MB），已取消读取。",
                metadata.len() / 1024 / 1024
            )));
        }
        let bytes = fs::read(&target)
            .map_err(|error| to_user_error(format!("无法读取文件：{}", error)))?;
        // 优先按 UTF-8 解码，失败时回退 GBK，兼容中文 Windows 下 Maven 产生的日志
        let content = match std::str::from_utf8(&bytes) {
            Ok(value) => value.to_string(),
            Err(_) => {
                let (decoded, _, _) = encoding_rs::GBK.decode(&bytes);
                decoded.into_owned()
            }
        };
        Ok(content)
    })
    .await;
    match &result {
        Ok(content) => app_logger::log_info(
            &app,
            "data.read_text.done",
            format!("path={}, size={}", path, content.len()),
        ),
        Err(error) => app_logger::log_error(&app, "data.read_text.failed", format!("error={}", error)),
    }
    result
}

/// 打开应用数据目录（数据库与日志都在里面）
#[tauri::command]
pub async fn open_app_data_dir(app: AppHandle) -> AppResult<()> {
    let dir = storage::app_data_dir(&app)?;
    crate::commands::filesystem::open_path_in_explorer(app, dir.to_string_lossy().to_string()).await
}

/// 按指定保留策略清理过期日志，返回删除的文件数量
#[tauri::command]
pub async fn cleanup_logs(
    app: AppHandle,
    retention_days: Option<u32>,
    build_log_limit: Option<u32>,
) -> AppResult<u32> {
    app_logger::log_info(
        &app,
        "data.logs.cleanup.start",
        format!("retention_days={:?}, build_log_limit={:?}", retention_days, build_log_limit),
    );
    let task_app = app.clone();
    let result = blocking::run(move || {
        app_logger::cleanup_logs_now(&task_app, retention_days, build_log_limit)
    })
    .await;
    match &result {
        Ok(removed) => app_logger::log_info(
            &app,
            "data.logs.cleanup.done",
            format!("removed={}", removed),
        ),
        Err(error) => app_logger::log_error(
            &app,
            "data.logs.cleanup.failed",
            format!("error={}", error),
        ),
    }
    result
}
