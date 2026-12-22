use crate::error::{to_user_error, AppResult};
use crate::models::build::BuildArtifact;
use crate::services::{app_logger, blocking};
use crate::services::process_utils::CREATE_NO_WINDOW;
use chrono::{DateTime, Utc};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tauri::AppHandle;

#[tauri::command]
pub async fn open_path_in_explorer(app: AppHandle, path: String) -> AppResult<()> {
    // 路径探测与启动 explorer 放到后台线程，网络盘路径不会卡住主线程
    blocking::run(move || {
        app_logger::log_info(&app, "filesystem.open.start", format!("path={}", path));
        let target = PathBuf::from(&path);
        let existing_target = if target.exists() {
            target.clone()
        } else {
            nearest_existing_parent(&target).ok_or_else(|| {
                app_logger::log_error(
                    &app,
                    "filesystem.open.failed",
                    format!("path={}, error=路径不存在且没有可打开的上级目录", path),
                );
                to_user_error(format!("路径不存在：{}", path))
            })?
        };

        let mut command = Command::new("explorer");
        if target.exists() && target.is_file() {
            command.arg("/select,").arg(target);
        } else {
            command.arg(existing_target);
        }
        let result = command
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| to_user_error(format!("无法打开资源管理器：{}", error)));

        match &result {
            Ok(_) => app_logger::log_info(&app, "filesystem.open.success", format!("path={}", path)),
            Err(error) => app_logger::log_error(
                &app,
                "filesystem.open.failed",
                format!("path={}, error={}", path, error),
            ),
        }
        result?;

        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn scan_build_artifacts(
    app: AppHandle,
    project_root: String,
    module_path: String,
    since_millis: Option<u64>,
) -> AppResult<Vec<BuildArtifact>> {
    app_logger::log_info(
        &app,
        "filesystem.artifacts.scan.start",
        format!(
            "project_root={}, module_path={}, since_millis={:?}",
            project_root, module_path, since_millis
        ),
    );

    let result = blocking::run(move || {
        scan_build_artifacts_sync(&project_root, &module_path, since_millis)
    })
    .await;
    match &result {
        Ok(artifacts) => app_logger::log_info(
            &app,
            "filesystem.artifacts.scan.success",
            format!("count={}", artifacts.len()),
        ),
        Err(error) => app_logger::log_error(
            &app,
            "filesystem.artifacts.scan.failed",
            format!("error={}", error),
        ),
    }
    result
}

/// 扫描构建产物。
///
/// `since_millis` 为本次构建的开始时间（epoch 毫秒）时，只返回在此之后被写过的文件，
/// 即「本次构建真正产出的产物」，避免把历史遗留的同名 jar 也算进来。
/// 若一次构建没有重新打包任何模块（例如只跑到了 compile），过滤结果会为空，
/// 此时回退为不过滤，避免出现「构建成功但产物为空」的误导。
fn scan_build_artifacts_sync(
    project_root: &str,
    module_path: &str,
    since_millis: Option<u64>,
) -> AppResult<Vec<BuildArtifact>> {
    let root = PathBuf::from(project_root);
    if !root.exists() {
        return Err(to_user_error(format!("项目路径不存在：{}", project_root)));
    }

    let module_paths = module_path
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>();

    fn collect(
        root: &Path,
        module_paths: &[&str],
        since: Option<std::time::SystemTime>,
    ) -> AppResult<Vec<BuildArtifact>> {
    let mut artifacts = Vec::new();
    if module_paths.is_empty() {
        scan_target_dirs(root, root, &mut artifacts, since, 0)?;
    } else {
            for module in module_paths {
                let module_root = root.join(module);
                scan_target_dir(root, &module_root.join("target"), module, &mut artifacts, since)?;
            }
        }
        artifacts.sort_by(|left, right| {
            right
                .modified_at
                .cmp(&left.modified_at)
                .then_with(|| right.size_bytes.cmp(&left.size_bytes))
        });
        artifacts.truncate(20);
        Ok(artifacts)
    }

    let since = since_millis
        .filter(|value| *value > 0)
        .map(|value| std::time::UNIX_EPOCH + std::time::Duration::from_millis(value));

    let artifacts = collect(&root, &module_paths, since)?;
    if artifacts.is_empty() && since.is_some() {
        return collect(&root, &module_paths, None);
    }
    Ok(artifacts)
}

/// 目录递归深度上限：junction/符号链接环会让无深度限制的递归栈溢出
/// （pom 解析有 MAX_MODULE_DEPTH，这里保持同样的防御风格）。
const MAX_SCAN_DEPTH: usize = 16;

fn scan_target_dirs(
    project_root: &Path,
    current: &Path,
    artifacts: &mut Vec<BuildArtifact>,
    since: Option<std::time::SystemTime>,
    depth: usize,
) -> AppResult<()> {
    if depth > MAX_SCAN_DEPTH {
        return Ok(());
    }
    let entries = match fs::read_dir(current) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };

    for entry in entries {
        let entry = entry.map_err(|error| format!("无法读取目录：{}", error))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        if path.file_name().and_then(|name| name.to_str()) == Some("target") {
            let module_path = path
                .parent()
                .and_then(|parent| parent.strip_prefix(project_root).ok())
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            scan_target_dir(project_root, &path, &module_path, artifacts, since)?;
        } else if !is_ignored_dir(&path) {
            scan_target_dirs(project_root, &path, artifacts, since, depth + 1)?;
        }
    }

    Ok(())
}

fn scan_target_dir(
    project_root: &Path,
    target_dir: &Path,
    module_path: &str,
    artifacts: &mut Vec<BuildArtifact>,
    since: Option<std::time::SystemTime>,
) -> AppResult<()> {
    if !target_dir.exists() {
        return Ok(());
    }

    let entries = fs::read_dir(target_dir).map_err(|error| {
        format!(
            "无法读取构建产物目录 {}：{}",
            target_dir.to_string_lossy(),
            error
        )
    })?;

    for entry in entries {
        let entry = entry.map_err(|error| format!("无法读取构建产物：{}", error))?;
        let path = entry.path();
        if !path.is_file() || !is_package_file(&path) {
            continue;
        }

        let metadata = entry
            .metadata()
            .map_err(|error| format!("无法读取构建产物信息：{}", error))?;
        // 只要本次构建写过的文件：过滤掉历史遗留产物
        if let Some(since) = since {
            match metadata.modified() {
                Ok(modified) if modified >= since => {}
                _ => continue,
            }
        }
        let modified_at = metadata
            .modified()
            .ok()
            .map(DateTime::<Utc>::from)
            .map(|time| time.to_rfc3339());
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();
        let file_name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();
        let normalized_module_path = if module_path.is_empty() {
            path.parent()
                .and_then(|parent| parent.parent())
                .and_then(|parent| parent.strip_prefix(project_root).ok())
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default()
        } else {
            module_path.replace('\\', "/")
        };

        artifacts.push(BuildArtifact {
            path: path.to_string_lossy().to_string(),
            file_name,
            extension,
            size_bytes: metadata.len(),
            modified_at,
            module_path: normalized_module_path,
        });
    }

    Ok(())
}

/// 识别构建产物文件类型。除 jar/war 外，补充常见的 zip/ear 与 tar.gz 分发包，
/// 避免前端静态资源包、分发压缩包被漏掉。
/// 删除产物的路径约束：
/// - 位于项目根目录内；
/// - 直接位于名为 `target` 的目录下（与产物扫描范围一致）；
/// - 文件名符合构建产物扩展名；
/// - 项目根确实是 Maven 项目（存在 pom.xml）。
fn is_artifact_target_path(canonical_root: &Path, canonical_target: &Path) -> bool {
    if !canonical_target.starts_with(canonical_root) {
        return false;
    }
    let in_target_dir = canonical_target
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("target"));
    in_target_dir && is_package_file(canonical_target) && canonical_root.join("pom.xml").is_file()
}

fn is_package_file(path: &Path) -> bool {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if file_name.ends_with(".tar.gz") || file_name.ends_with(".tar.bz2") {
        return true;
    }
    matches!(
        path.extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase())
            .as_deref(),
        Some("jar") | Some("war") | Some("zip") | Some("ear")
    )
}

#[tauri::command]
pub async fn delete_build_artifact(
    app: AppHandle,
    path: String,
    record_only: Option<bool>,
    project_root: Option<String>,
) -> AppResult<()> {
    // remove_file 可能被杀毒软件锁文件阻塞数秒，放到 blocking 线程避免卡主线程
    blocking::run(move || {
        app_logger::log_info(
            &app,
            "filesystem.artifact.delete.start",
            format!(
                "path={}, record_only={:?}, project_root={:?}",
                path, record_only, project_root
            ),
        );

        if record_only.unwrap_or(false) {
            app_logger::log_info(
                &app,
                "filesystem.artifact.delete.record_only",
                format!("path={}, reason=仅删除记录", path),
            );
            return Ok(());
        }

        let target = PathBuf::from(&path);
        if !target.exists() {
            app_logger::log_info(
                &app,
                "filesystem.artifact.delete.skipped",
                format!("path={}, reason=文件已不存在", path),
            );
            return Ok(());
        }
        if !target.is_file() {
            app_logger::log_error(
                &app,
                "filesystem.artifact.delete.failed",
                format!("path={}, error=路径不是文件", path),
            );
            return Err(to_user_error(format!("路径不是文件：{}", path)));
        }

        // 删除必须有项目根目录约束：缺失时直接拒绝，避免退化为无约束的任意文件删除
        let root = match project_root.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
            Some(root) => root,
            None => {
                app_logger::log_error(
                    &app,
                    "filesystem.artifact.delete.rejected",
                    format!("path={}, error=缺少项目根目录约束", path),
                );
                return Err(to_user_error(format!(
                    "缺少项目根目录信息，已拒绝删除：{}",
                    path
                )));
            }
        };
        let root_path = PathBuf::from(root);
        let (canonical_target, canonical_root) = match (fs::canonicalize(&target), fs::canonicalize(&root_path)) {
            (Ok(canonical_target), Ok(canonical_root)) => (canonical_target, canonical_root),
            _ => {
                app_logger::log_error(
                    &app,
                    "filesystem.artifact.delete.rejected",
                    format!("path={}, root={}, error=路径无法解析", path, root),
                );
                return Err(to_user_error(format!(
                    "拒绝删除项目目录之外的文件：{}",
                    path
                )));
            }
        };
        // 仅允许删除项目根下 target 目录中、符合构建产物类型的文件，避免被传入的
        // project_root 放大成任意文件删除。项目根必须真的包含 pom.xml。
        if !is_artifact_target_path(&canonical_root, &canonical_target) {
            app_logger::log_error(
                &app,
                "filesystem.artifact.delete.rejected",
                format!("path={}, root={}, error=不是项目 target 目录下的构建产物", path, root),
            );
            return Err(to_user_error(format!(
                "只允许删除项目 target 目录下的构建产物：{}",
                path
            )));
        }

        fs::remove_file(&canonical_target).map_err(|error| {
            app_logger::log_error(
                &app,
                "filesystem.artifact.delete.failed",
                format!("path={}, error={}", path, error),
            );
            to_user_error(format!("无法删除文件 {}：{}", path, error))
        })?;
        app_logger::log_info(
            &app,
            "filesystem.artifact.delete.success",
            format!("path={}", path),
        );
        Ok(())
    })
    .await
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupArtifactsResult {
    pub removed_count: u32,
    pub freed_bytes: u64,
}

/// 清理项目下 target 目录中超过指定天数的旧构建产物（仅匹配产物文件类型）。
#[tauri::command]
pub async fn cleanup_old_artifacts(
    app: AppHandle,
    project_root: String,
    older_than_days: u32,
) -> AppResult<CleanupArtifactsResult> {
    let days = older_than_days.clamp(1, 3650);
    app_logger::log_info(
        &app,
        "filesystem.artifacts.cleanup.start",
        format!("project_root={}, days={}", project_root, days),
    );
    let log_root = project_root.clone();
    let result = blocking::run(move || cleanup_old_artifacts_sync(&project_root, days)).await;
    match &result {
        Ok(cleanup) => app_logger::log_info(
            &app,
            "filesystem.artifacts.cleanup.done",
            format!(
                "project_root={}, removed={}, freed_bytes={}",
                log_root, cleanup.removed_count, cleanup.freed_bytes
            ),
        ),
        Err(error) => app_logger::log_error(
            &app,
            "filesystem.artifacts.cleanup.failed",
            format!("project_root={}, error={}", log_root, error),
        ),
    }
    result
}

fn cleanup_old_artifacts_sync(
    project_root: &str,
    older_than_days: u32,
) -> AppResult<CleanupArtifactsResult> {
    let root = PathBuf::from(project_root);
    if !root.is_dir() {
        return Err(to_user_error(format!("项目目录不存在：{}", project_root)));
    }
    if !root.join("pom.xml").is_file() {
        return Err(to_user_error(
            "所选目录不是有效的 Maven 项目：缺少 pom.xml。".to_string(),
        ));
    }
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(
            older_than_days as u64 * 24 * 60 * 60,
        ))
        .unwrap_or(std::time::UNIX_EPOCH);
    let mut result = CleanupArtifactsResult {
        removed_count: 0,
        freed_bytes: 0,
    };
    cleanup_old_artifacts_walk(&root, cutoff, 0, &mut result);
    Ok(result)
}

fn cleanup_old_artifacts_walk(
    dir: &Path,
    cutoff: std::time::SystemTime,
    depth: usize,
    result: &mut CleanupArtifactsResult,
) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.eq_ignore_ascii_case("target") {
            let Ok(target_entries) = fs::read_dir(&path) else {
                continue;
            };
            for target_entry in target_entries.flatten() {
                let file_path = target_entry.path();
                if !file_path.is_file() || !is_package_file(&file_path) {
                    continue;
                }
                let Ok(metadata) = target_entry.metadata() else {
                    continue;
                };
                let Ok(modified) = metadata.modified() else {
                    continue;
                };
                if modified >= cutoff {
                    continue;
                }
                if fs::remove_file(&file_path).is_ok() {
                    result.removed_count += 1;
                    result.freed_bytes += metadata.len();
                }
            }
        } else if !is_ignored_dir(&path) {
            cleanup_old_artifacts_walk(&path, cutoff, depth + 1, result);
        }
    }
}

fn nearest_existing_parent(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|candidate| candidate.exists())
        .map(Path::to_path_buf)
}

fn is_ignored_dir(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(".git") | Some("node_modules") | Some("dist") | Some(".idea")
    )
}

#[cfg(test)]
mod tests {
    use super::is_artifact_target_path;
    use std::fs;

    #[test]
    fn allows_only_target_package_files_under_maven_project() {
        let root = std::env::temp_dir().join(format!("packflow-fs-test-{}", uuid::Uuid::new_v4()));
        let target = root.join("module").join("target");
        fs::create_dir_all(&target).expect("create temp target dir");
        fs::write(root.join("pom.xml"), "<project/>").expect("write pom");
        let artifact = target.join("app.jar");
        let source = root.join("module").join("App.java");
        let non_package = target.join("notes.txt");
        fs::write(&artifact, b"jar").expect("write artifact");
        fs::write(&source, b"src").expect("write source");
        fs::write(&non_package, b"txt").expect("write non package");

        assert!(is_artifact_target_path(&root, &artifact));
        assert!(!is_artifact_target_path(&root, &source));
        assert!(!is_artifact_target_path(&root, &non_package));
        assert!(!is_artifact_target_path(
            &root.join("other-project"),
            &artifact
        ));

        let _ = fs::remove_dir_all(&root);
    }
}
