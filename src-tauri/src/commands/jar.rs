use crate::error::{to_user_error, AppResult};
use crate::services::{app_logger, blocking};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::AppHandle;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// 单次返回的条目上限：超大 jar（几万条目）只取前 N 条，避免一次把 UI 拖慢
const MAX_ENTRIES: usize = 5000;
const MANIFEST_PATH: &str = "META-INF/MANIFEST.MF";
/// 单个条目最多读取的字节数：只是预览，不必把几十兆的资源读进内存
const MAX_ENTRY_BYTES: u64 = 1024 * 1024;

/// 归档重建/恢复的全局写互斥：临时文件名固定，两次并发重建会同时截断
/// 同一个临时文件导致归档损坏。这是低频用户操作，一把全局锁足够，
/// 同时也挡住「更新」与「恢复」交叉进行。
static ARCHIVE_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 可直接按文本预览的扩展名（jar 内常见的配置、脚本与静态资源）
const TEXT_EXTENSIONS: &[&str] = &[
    "properties", "xml", "yml", "yaml", "json", "txt", "mf", "sql", "html", "htm", "css", "js",
    "ts", "tsx", "jsx", "sh", "cmd", "bat", "conf", "cfg", "ini", "md", "dtd", "xsd", "tld",
    "jsp", "ftl", "vm", "gradle", "pom", "csv", "log", "list", "policy", "kotlin_module",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarEntryInfo {
    pub name: String,
    pub size_bytes: u64,
    pub compressed_bytes: u64,
    pub is_directory: bool,
    /// 是否可以用文本方式预览（二进制类文件为 false）
    pub is_text: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarInspection {
    pub path: String,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub entry_count: usize,
    pub file_count: usize,
    pub entries: Vec<JarEntryInfo>,
    pub manifest: Option<String>,
    /// 条目数超过上限时为 true，表示只返回了部分内容
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarEntryContent {
    pub name: String,
    pub size_bytes: u64,
    pub is_text: bool,
    /// 超过单次读取上限时为 true，内容只包含前一段
    pub truncated: bool,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JarEntryUpdate {
    pub name: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarUpdateResult {
    /// 本次写入的条目名（按归档内出现顺序）
    pub updated_names: Vec<String>,
    /// 修改前的自动备份路径
    pub backup_path: String,
    /// 因内容变更而移除的签名文件（保留会导致 Java 拒绝加载）
    pub removed_signatures: Vec<String>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarBackupInfo {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub modified_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarRestoreResult {
    /// 恢复前对当前归档新做的备份路径
    pub backup_path: String,
    pub size_bytes: u64,
}

/// jarsigner 生成的签名文件：条目内容一变，签名必然不匹配
fn is_signature_file(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let file = match upper.strip_prefix("META-INF/") {
        Some(file) => file,
        None => return false,
    };
    // 签名文件位于 META-INF 顶层，子目录里的同名文件不算
    if file.contains('/') {
        return false;
    }
    file.ends_with(".SF")
        || file.ends_with(".RSA")
        || file.ends_with(".DSA")
        || file.ends_with(".EC")
        || file.starts_with("SIG-")
}

fn ensure_archive_path(raw: &str) -> AppResult<PathBuf> {
    let path = PathBuf::from(raw.trim());
    if !path.is_file() {
        return Err(to_user_error(format!("文件不存在：{}", raw)));
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "jar" | "war" | "ear" | "zip") {
        return Err(to_user_error(format!(
            "仅支持查看 jar / war / ear / zip 归档：{}",
            raw
        )));
    }
    Ok(path)
}

/// 判断条目能否按文本预览：先看扩展名，再用 NUL 字节兜底排除二进制
fn is_text_entry(name: &str, head: &[u8]) -> bool {
    let lower = name.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    if matches!(file_name, "license" | "notice" | "manifest.mf") {
        return true;
    }
    let extension = match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => extension,
        _ => return false,
    };
    if !TEXT_EXTENSIONS.contains(&extension) {
        return false;
    }
    // 文本文件不应包含 NUL 字节
    !head.contains(&0)
}

/// 读取归档条目与 MANIFEST。只读中央目录，不解压普通条目内容，开销很小。
fn read_archive(path: &Path) -> AppResult<(Vec<JarEntryInfo>, Option<String>, bool)> {
    let file = File::open(path)
        .map_err(|error| to_user_error(format!("无法打开归档文件：{}", error)))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|error| to_user_error(format!("无法解析归档文件：{}", error)))?;

    let total = archive.len();
    let mut entries: Vec<JarEntryInfo> = Vec::with_capacity(total.min(MAX_ENTRIES));
    let mut manifest: Option<String> = None;
    let mut truncated = false;

    for index in 0..total {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| to_user_error(format!("无法读取归档条目：{}", error)))?;
        let name = entry.name().to_string();
        let is_directory = entry.is_dir();
        let size_bytes = entry.size();
        let compressed_bytes = entry.compressed_size();
        let is_manifest = !is_directory && name.eq_ignore_ascii_case(MANIFEST_PATH);
        let keep_entry = entries.len() < MAX_ENTRIES;

        // 统一先读前 512 字节：既用于文本判定，也是 MANIFEST 的开头部分。
        // 只在需要该条目的信息时才读，避免超大归档做无谓解压。
        let mut head: Vec<u8> = Vec::new();
        if !is_directory && (keep_entry || is_manifest) {
            let mut buffer = vec![0u8; 512];
            let read = entry.read(&mut buffer).unwrap_or(0);
            buffer.truncate(read);
            head = buffer;
        }

        if manifest.is_none() && is_manifest {
            let mut content = String::from_utf8_lossy(&head).to_string();
            let mut rest = Vec::new();
            // 限制 MANIFEST 读取总量：畸形超大条目不该被整个读进内存。
            // 用 by_ref 继续从 512 字节之后读，条目对象本身仍留在循环里使用。
            let remaining = MAX_ENTRY_BYTES.saturating_sub(head.len() as u64);
            if entry
                .by_ref()
                .take(remaining)
                .read_to_end(&mut rest)
                .is_ok()
            {
                content.push_str(&String::from_utf8_lossy(&rest));
            }
            manifest = Some(content);
        }

        if keep_entry {
            entries.push(JarEntryInfo {
                name,
                size_bytes,
                compressed_bytes,
                is_directory,
                is_text: !is_directory && is_text_entry(&entry.name(), &head),
            });
        } else {
            truncated = true;
        }
    }

    Ok((entries, manifest, truncated))
}

#[tauri::command]
pub async fn inspect_jar(app: AppHandle, path: String) -> AppResult<JarInspection> {
    app_logger::log_info(&app, "jar.inspect.start", format!("path={}", path));
    let task_path = path.clone();
    let result = blocking::run(move || {
        let target = ensure_archive_path(&task_path)?;
        let file_size_bytes = std::fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
        let (entries, manifest, truncated) = read_archive(&target)?;
        let file_count = entries.iter().filter(|entry| !entry.is_directory).count();
        let file_name = target
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();
        Ok(JarInspection {
            path: target.to_string_lossy().to_string(),
            file_name,
            file_size_bytes,
            entry_count: entries.len(),
            file_count,
            entries,
            manifest,
            truncated,
        })
    })
    .await;

    match &result {
        Ok(inspection) => app_logger::log_info(
            &app,
            "jar.inspect.done",
            format!(
                "path={}, entries={}, truncated={}",
                path, inspection.entry_count, inspection.truncated
            ),
        ),
        Err(error) => app_logger::log_error(&app, "jar.inspect.failed", format!("error={}", error)),
    }
    result
}

/// 读取归档中单个条目的内容：文本类文件直接返回原文，二进制只回传元信息。
#[tauri::command]
pub async fn read_jar_entry(
    app: AppHandle,
    path: String,
    entry_name: String,
) -> AppResult<JarEntryContent> {
    app_logger::log_info(
        &app,
        "jar.entry.start",
        format!("path={}, entry={}", path, entry_name),
    );
    let task_path = path.clone();
    let task_entry = entry_name.clone();
    let result = blocking::run(move || {
        let target = ensure_archive_path(&task_path)?;
        let file = File::open(&target)
            .map_err(|error| to_user_error(format!("无法打开归档文件：{}", error)))?;
        let mut archive = ZipArchive::new(file)
            .map_err(|error| to_user_error(format!("无法解析归档文件：{}", error)))?;
        let mut entry = archive
            .by_name(&task_entry)
            .map_err(|_| to_user_error(format!("归档中不存在条目：{}", task_entry)))?;
        if entry.is_dir() {
            return Err(to_user_error("目录条目没有内容可查看。".to_string()));
        }

        let size_bytes = entry.size();
        let mut buffer = Vec::new();
        entry
            .by_ref()
            .take(MAX_ENTRY_BYTES)
            .read_to_end(&mut buffer)
            .map_err(|error| to_user_error(format!("无法读取条目内容：{}", error)))?;

        let is_text = is_text_entry(&task_entry, &buffer);
        Ok(JarEntryContent {
            name: task_entry,
            size_bytes,
            is_text,
            truncated: size_bytes > MAX_ENTRY_BYTES,
            content: if is_text {
                String::from_utf8_lossy(&buffer).to_string()
            } else {
                String::new()
            },
        })
    })
    .await;

    match &result {
        Ok(content) => app_logger::log_info(
            &app,
            "jar.entry.done",
            format!(
                "entry={}, size={}, is_text={}, truncated={}",
                content.name, content.size_bytes, content.is_text, content.truncated
            ),
        ),
        Err(error) => app_logger::log_error(&app, "jar.entry.failed", format!("error={}", error)),
    }
    result
}

/// 生成不冲突的备份路径并复制原文件。
/// 时间戳带毫秒，同毫秒内再叠加序号：同一秒内的连续保存/恢复
/// 不再把上一份备份静默覆盖掉。
fn copy_backup(source: &Path, file_name: &str) -> AppResult<PathBuf> {
    let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S%3f");
    let mut backup_path = source.with_file_name(format!("{}.bak-{}", file_name, timestamp));
    let mut counter = 0u32;
    while backup_path.exists() {
        counter += 1;
        if counter > 999 {
            return Err(to_user_error(
                "无法创建备份：同名备份文件过多，请先清理旧备份。".to_string(),
            ));
        }
        backup_path = source.with_file_name(format!("{}.bak-{}-{}", file_name, timestamp, counter));
    }
    std::fs::copy(source, &backup_path)
        .map_err(|error| to_user_error(format!("无法创建备份文件：{}", error)))?;
    Ok(backup_path)
}

/// 强制把文件内容落盘。替换前的最后一步：掉电时不至于留下 0 字节的目标文件。
fn sync_file(path: &Path) -> AppResult<()> {
    let handle = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| to_user_error(format!("无法写入文件：{}", error)))?;
    handle
        .sync_all()
        .map_err(|error| to_user_error(format!("无法写入文件：{}", error)))
}

/// 校验条目是否允许在线编辑写回。
/// `read_jar_entry` 最多只读取前 1 MB，超过上限的条目无法在 UI 中拿到完整内容；
/// 若允许覆盖写回，就会把截断后的内容静默写进归档。前端已禁用编辑，这里再兜底一次。
fn ensure_entry_editable_size(name: &str, size: u64) -> AppResult<()> {
    if size > MAX_ENTRY_BYTES {
        return Err(to_user_error(format!(
            "条目超过 1 MB，仅支持查看与复制，不支持在线编辑保存：{}",
            name
        )));
    }
    Ok(())
}

/// 重组归档并替换若干条目的内容。
/// 流程：校验条目 → 扫描签名 → 备份原文件 → 写临时归档 → 原子替换。
/// 签名文件（META-INF/*.SF 等）必须一并移除：内容已变，保留它们会让 Java 直接拒绝加载。
/// 多个条目在同一次重建中完成，避免逐个保存时反复重建整个归档。
fn rewrite_entries(
    path: &Path,
    updates: &[(String, Vec<u8>)],
) -> AppResult<(Vec<String>, String, Vec<String>, u64)> {
    if updates.is_empty() {
        return Err(to_user_error("没有需要写入的条目。".to_string()));
    }

    let source = File::open(path)
        .map_err(|error| to_user_error(format!("无法打开归档文件：{}", error)))?;
    let mut archive = ZipArchive::new(source)
        .map_err(|error| to_user_error(format!("无法解析归档文件：{}", error)))?;

    for (name, _) in updates {
        let entry = archive
            .by_name(name)
            .map_err(|_| to_user_error(format!("归档中不存在条目：{}", name)))?;
        if entry.is_dir() {
            return Err(to_user_error(format!("目录条目不支持修改：{}", name)));
        }
        ensure_entry_editable_size(name, entry.size())?;
    }

    let mut signatures: Vec<String> = Vec::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| to_user_error(format!("无法读取归档条目：{}", error)))?;
        let name = entry.name().to_string();
        if is_signature_file(&name) {
            signatures.push(name);
        }
    }

    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("archive");
    let backup_path = copy_backup(path, file_name)?;

    // 临时文件与目标同目录，保证可以原子替换。
    // create_new 独占创建：即使存在上次崩溃遗留的临时文件也先清掉，避免写入中途混入旧数据。
    let temp_path = path.with_file_name(format!(".{}.updating", file_name));
    let _ = std::fs::remove_file(&temp_path);
    let updates: HashMap<&str, &[u8]> = updates
        .iter()
        .map(|(name, content)| (name.as_str(), content.as_slice()))
        .collect();

    let rewritten = (|| -> AppResult<(Vec<String>, u64)> {
        let target = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|error| to_user_error(format!("无法创建临时归档：{}", error)))?;
        let mut writer = ZipWriter::new(target);
        let mut written: Vec<String> = Vec::with_capacity(updates.len());
        let mut pending: HashSet<&str> = updates.keys().copied().collect();

        for index in 0..archive.len() {
            // 以 raw 模式读取：未修改的条目直接搬运原始压缩数据，
            // 跳过「解压 → 重新压缩」。这是大归档保存慢的根因 ——
            // 之前把所有 class 都解压重压了一遍，几十兆的包就要等很久。
            let entry = archive
                .by_index_raw(index)
                .map_err(|error| to_user_error(format!("无法读取归档条目：{}", error)))?;
            let name = entry.name().to_string();

            if is_signature_file(&name) {
                continue;
            }

            if let Some(content) = updates.get(name.as_str()) {
                pending.remove(name.as_str());
                written.push(name.clone());
                // 尽量保留原条目的压缩方式、时间戳与 Unix 权限；
                // 一律用默认选项会让脚本/资源在改写后丢失可执行位等属性
                let compression = match entry.compression() {
                    CompressionMethod::Stored => CompressionMethod::Stored,
                    _ => CompressionMethod::Deflated,
                };
                let mut entry_options =
                    SimpleFileOptions::default().compression_method(compression);
                if let Some(modified) = entry.last_modified() {
                    entry_options = entry_options.last_modified_time(modified);
                }
                if let Some(mode) = entry.unix_mode() {
                    entry_options = entry_options.unix_permissions(mode);
                }
                writer
                    .start_file(name.clone(), entry_options)
                    .map_err(|error| to_user_error(format!("无法写入条目 {}：{}", name, error)))?;
                writer
                    .write_all(content)
                    .map_err(|error| to_user_error(format!("无法写入新内容：{}", error)))?;
                continue;
            }

            // raw_copy_file 会连压缩方式与目录属性一起原样搬运
            writer
                .raw_copy_file(entry)
                .map_err(|error| to_user_error(format!("无法复制条目 {}：{}", name, error)))?;
        }

        if let Some(missing) = pending.iter().next() {
            return Err(to_user_error(format!("归档中不存在条目：{}", missing)));
        }

        writer
            .finish()
            .map_err(|error| to_user_error(format!("无法完成归档写入：{}", error)))?
            .sync_all()
            .map_err(|error| to_user_error(format!("无法写入临时归档：{}", error)))?;
        let size_bytes = std::fs::metadata(&temp_path).map(|meta| meta.len()).unwrap_or(0);
        Ok((written, size_bytes))
    })();

    let (written, size_bytes) = match rewritten {
        Ok(value) => value,
        Err(error) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
    };

    if let Err(error) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        // 替换失败时用备份还原，避免留下半截文件；
        // 还原也失败时必须如实告知，用户可从备份手动恢复
        return match std::fs::copy(&backup_path, path) {
            Ok(_) => Err(to_user_error(format!(
                "无法替换归档文件：{}（已从备份还原原文件）",
                error
            ))),
            Err(rollback_error) => Err(to_user_error(format!(
                "无法替换归档文件：{}；自动还原也失败（{}）。原文件可能已损坏，请从备份手动恢复：{}",
                error,
                rollback_error,
                backup_path.display()
            ))),
        };
    }

    Ok((
        written,
        backup_path.to_string_lossy().to_string(),
        signatures,
        size_bytes,
    ))
}

#[tauri::command]
pub async fn update_jar_entries(
    app: AppHandle,
    path: String,
    updates: Vec<JarEntryUpdate>,
) -> AppResult<JarUpdateResult> {
    let names = updates
        .iter()
        .map(|update| update.name.clone())
        .collect::<Vec<_>>()
        .join(",");
    app_logger::log_info(
        &app,
        "jar.update.start",
        format!("path={}, entries={}", path, names),
    );
    let task_path = path.clone();
    let result = blocking::run(move || {
        let target = ensure_archive_path(&task_path)?;
        // 全局锁串行化归档重建：固定临时文件名经不起两次并发重写
        let _write_guard = ARCHIVE_WRITE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // 同名条目只保留最后一次内容，避免归档里出现二义性
        let mut merged: HashMap<String, Vec<u8>> = HashMap::new();
        for update in updates {
            merged.insert(update.name, update.content.into_bytes());
        }
        let merged: Vec<(String, Vec<u8>)> = merged.into_iter().collect();
        let (updated_names, backup_path, removed_signatures, size_bytes) =
            rewrite_entries(&target, &merged)?;
        Ok(JarUpdateResult {
            updated_names,
            backup_path,
            removed_signatures,
            size_bytes,
        })
    })
    .await;

    match &result {
        Ok(update) => app_logger::log_info(
            &app,
            "jar.update.done",
            format!(
                "entries={}, backup={}, removed_signatures={}, size={}",
                update.updated_names.join(","),
                update.backup_path,
                update.removed_signatures.len(),
                update.size_bytes
            ),
        ),
        Err(error) => app_logger::log_error(&app, "jar.update.failed", format!("error={}", error)),
    }
    result
}

/// 备份文件名是否严格符合 `<归档名>.bak-YYYYMMDD-HHMMSSmmm[-N]` 规则。
/// 仅校验前缀会放过 `app.jar.bak-notes.txt` 这类同目录文件。
fn is_valid_backup_file_name(archive_file_name: &str, backup_name: &str) -> bool {
    let prefix = format!("{}.bak-", archive_file_name);
    let Some(suffix) = backup_name.strip_prefix(&prefix) else {
        return false;
    };
    let (stamp, counter) = match suffix.split_once('-') {
        Some((date, rest)) => match rest.split_once('-') {
            Some((time, counter)) => (format!("{}-{}", date, time), Some(counter)),
            None => (format!("{}-{}", date, rest), None),
        },
        None => return false,
    };
    let bytes = stamp.as_bytes();
    let stamp_ok = bytes.len() == 18
        && bytes[8] == b'-'
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[9..].iter().all(u8::is_ascii_digit);
    if !stamp_ok {
        return false;
    }
    match counter {
        None => true,
        Some(value) => {
            !value.is_empty()
                && value.len() <= 3
                && value.bytes().all(|byte| byte.is_ascii_digit())
                && value
                    .parse::<u32>()
                    .is_ok_and(|number| (1..=999).contains(&number))
        }
    }
}

/// 校验备份路径：必须是目标归档的同目录兄弟文件，且文件名符合 `<归档名>.bak-时间戳`，
/// 防止借备份管理之名操作任意文件。
fn ensure_backup_path(archive_raw: &str, backup_raw: &str) -> AppResult<(PathBuf, PathBuf)> {
    let archive = ensure_archive_path(archive_raw)?;
    let file_name = archive
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();

    let backup = PathBuf::from(backup_raw.trim());
    if !backup.is_file() {
        return Err(to_user_error(format!("备份文件不存在：{}", backup_raw)));
    }
    let same_parent = match (
        archive.parent().and_then(|path| std::fs::canonicalize(path).ok()),
        backup.parent().and_then(|path| std::fs::canonicalize(path).ok()),
    ) {
        (Some(archive_parent), Some(backup_parent)) => archive_parent == backup_parent,
        _ => false,
    };
    if !same_parent {
        return Err(to_user_error("备份文件必须与归档位于同一目录。".to_string()));
    }
    let backup_name = backup
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if !is_valid_backup_file_name(file_name, backup_name) {
        return Err(to_user_error(format!(
            "该文件不是 {} 的自动备份：{}",
            file_name, backup_raw
        )));
    }
    Ok((archive, backup))
}

/// 列出归档同目录下的全部自动备份（`<归档名>.bak-*`），按时间倒序。
#[tauri::command]
pub async fn list_jar_backups(app: AppHandle, path: String) -> AppResult<Vec<JarBackupInfo>> {
    let _ = &app;
    let task_path = path.clone();
    blocking::run(move || {
        let target = ensure_archive_path(&task_path)?;
        let file_name = target
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let parent = target
            .parent()
            .ok_or_else(|| to_user_error("无法定位归档所在目录。".to_string()))?;

        let mut backups: Vec<JarBackupInfo> = Vec::new();
        let dir = std::fs::read_dir(parent)
            .map_err(|error| to_user_error(format!("无法读取归档目录：{}", error)))?;
        for item in dir.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            if !is_valid_backup_file_name(file_name, &name) {
                continue;
            }
            let meta = match item.metadata() {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            let modified_at = meta
                .modified()
                .ok()
                .map(|time| {
                    chrono::DateTime::<chrono::Local>::from(time)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_default();
            backups.push(JarBackupInfo {
                path: item.path().to_string_lossy().to_string(),
                file_name: name,
                size_bytes: meta.len(),
                modified_at,
            });
        }
        // 文件名带时间戳，但 mtime 更能反映真实写入时间；两者都缺失时按名称兜底
        backups.sort_by(|a, b| {
            b.modified_at
                .partial_cmp(&a.modified_at)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.file_name.cmp(&a.file_name))
        });
        Ok(backups)
    })
    .await
}

/// 删除选中的备份文件（逐个校验与归档的同目录兄弟关系）。
#[tauri::command]
pub async fn delete_jar_backups(
    app: AppHandle,
    path: String,
    backup_paths: Vec<String>,
) -> AppResult<usize> {
    app_logger::log_info(
        &app,
        "jar.backup.delete",
        format!("path={}, count={}", path, backup_paths.len()),
    );
    let task_path = path.clone();
    blocking::run(move || {
        if backup_paths.is_empty() {
            return Err(to_user_error("没有选择要删除的备份。".to_string()));
        }
        // 与归档重建/恢复互斥：避免在保存或恢复过程中删掉作为回滚依据的安全备份
        let _write_guard = ARCHIVE_WRITE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut deleted = 0usize;
        for backup_raw in &backup_paths {
            let (_archive, backup) = ensure_backup_path(&task_path, backup_raw)?;
            std::fs::remove_file(&backup)
                .map_err(|error| to_user_error(format!("无法删除备份文件：{}", error)))?;
            deleted += 1;
        }
        Ok(deleted)
    })
    .await
}

/// 用备份恢复归档：先把当前文件另存为新备份，再原子替换，失败可再回退。
#[tauri::command]
pub async fn restore_jar_backup(
    app: AppHandle,
    path: String,
    backup_path: String,
) -> AppResult<JarRestoreResult> {
    app_logger::log_info(
        &app,
        "jar.backup.restore",
        format!("path={}, backup={}", path, backup_path),
    );
    let task_path = path.clone();
    let task_backup = backup_path.clone();
    let result = blocking::run(move || {
        let (archive, backup) = ensure_backup_path(&task_path, &task_backup)?;
        // 与 update_jar_entries 互斥：两边都会整包重写并使用固定临时文件名
        let _write_guard = ARCHIVE_WRITE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());

        // 恢复前校验备份本身是合法归档，避免把误命名或损坏的文件覆盖到产物上
        {
            let backup_file = File::open(&backup)
                .map_err(|error| to_user_error(format!("无法读取备份文件：{}", error)))?;
            ZipArchive::new(backup_file).map_err(|error| {
                to_user_error(format!("备份文件不是有效的归档，已取消恢复：{}", error))
            })?;
        }

        let file_name = archive
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("archive");
        let safety_path = copy_backup(&archive, file_name)?;

        let temp_path = archive.with_file_name(format!(".{}.restoring", file_name));
        let _ = std::fs::remove_file(&temp_path);
        let outcome = (|| -> AppResult<u64> {
            std::fs::copy(&backup, &temp_path)
                .map_err(|error| to_user_error(format!("无法读取备份内容：{}", error)))?;
            sync_file(&temp_path)?;
            std::fs::rename(&temp_path, &archive)
                .map_err(|error| to_user_error(format!("无法替换归档文件：{}", error)))?;
            Ok(std::fs::metadata(&archive).map(|meta| meta.len()).unwrap_or(0))
        })();

        match outcome {
            Ok(size_bytes) => Ok(JarRestoreResult {
                backup_path: safety_path.to_string_lossy().to_string(),
                size_bytes,
            }),
            Err(error) => {
                let _ = std::fs::remove_file(&temp_path);
                // 替换失败时回退到恢复前的状态；回退失败必须如实告知
                match std::fs::copy(&safety_path, &archive) {
                    Ok(_) => Err(error),
                    Err(rollback_error) => Err(to_user_error(format!(
                        "{}；自动回退也失败（{}）。归档当前状态未知，请从安全备份手动恢复：{}",
                        error,
                        rollback_error,
                        safety_path.display()
                    ))),
                }
            }
        }
    })
    .await;

    match &result {
        Ok(restored) => app_logger::log_info(
            &app,
            "jar.backup.restore.done",
            format!(
                "backup={}, safety={}, size={}",
                backup_path, restored.backup_path, restored.size_bytes
            ),
        ),
        Err(error) => {
            app_logger::log_error(&app, "jar.backup.restore.failed", format!("error={}", error));
        }
    }
    result
}

const MAX_DIFF_TEXT_ENTRIES: usize = 50;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarDiffEntry {
    pub name: String,
    pub size_before: Option<u64>,
    pub size_after: Option<u64>,
    pub is_text: bool,
    pub content_before: Option<String>,
    pub content_after: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JarArchiveDiff {
    pub path_a: String,
    pub path_b: String,
    pub added: Vec<JarDiffEntry>,
    pub removed: Vec<JarDiffEntry>,
    pub changed: Vec<JarDiffEntry>,
    pub unchanged_count: usize,
    pub truncated: bool,
}

fn looks_like_text_name(name: &str) -> bool {
    // 空内容只做扩展名判断，用于决定是否值得解压读取内容
    is_text_entry(name, &[])
}

fn collect_archive_meta(
    archive: &mut ZipArchive<File>,
) -> AppResult<(HashMap<String, (u64, u32)>, bool)> {
    let total = archive.len();
    let truncated = total > MAX_ENTRIES;
    let mut map = HashMap::new();
    for index in 0..total.min(MAX_ENTRIES) {
        let entry = archive
            .by_index_raw(index)
            .map_err(|error| to_user_error(format!("无法读取归档条目：{}", error)))?;
        if entry.is_dir() {
            continue;
        }
        map.insert(entry.name().to_string(), (entry.size(), entry.crc32()));
    }
    Ok((map, truncated))
}

fn read_entry_preview(archive: &mut ZipArchive<File>, name: &str) -> (bool, Option<String>) {
    let Ok(mut entry) = archive.by_name(name) else {
        return (false, None);
    };
    let mut buffer = Vec::new();
    if entry.by_ref().take(MAX_ENTRY_BYTES).read_to_end(&mut buffer).is_err() {
        return (false, None);
    }
    let is_text = is_text_entry(name, &buffer);
    if is_text {
        (true, Some(String::from_utf8_lossy(&buffer).to_string()))
    } else {
        (false, None)
    }
}

fn diff_jar_archives_sync(path_a: &str, path_b: &str) -> AppResult<JarArchiveDiff> {
    let target_a = ensure_archive_path(path_a)?;
    let target_b = ensure_archive_path(path_b)?;
    let file_a = File::open(&target_a)
        .map_err(|error| to_user_error(format!("无法打开归档文件：{}", error)))?;
    let mut archive_a = ZipArchive::new(file_a)
        .map_err(|error| to_user_error(format!("无法解析归档文件：{}", error)))?;
    let file_b = File::open(&target_b)
        .map_err(|error| to_user_error(format!("无法打开归档文件：{}", error)))?;
    let mut archive_b = ZipArchive::new(file_b)
        .map_err(|error| to_user_error(format!("无法解析归档文件：{}", error)))?;

    let (meta_a, truncated_a) = collect_archive_meta(&mut archive_a)?;
    let (meta_b, truncated_b) = collect_archive_meta(&mut archive_b)?;

    let mut added_names: Vec<String> = meta_b
        .keys()
        .filter(|name| !meta_a.contains_key(*name))
        .cloned()
        .collect();
    added_names.sort();
    let mut removed_names: Vec<String> = meta_a
        .keys()
        .filter(|name| !meta_b.contains_key(*name))
        .cloned()
        .collect();
    removed_names.sort();
    let mut changed_names: Vec<String> = meta_a
        .iter()
        .filter_map(|(name, (size_a, crc_a))| {
            meta_b
                .get(name)
                .filter(|(size_b, crc_b)| size_a != size_b || crc_a != crc_b)
                .map(|_| name.clone())
        })
        .collect();
    changed_names.sort();
    let common_count = meta_a.keys().filter(|name| meta_b.contains_key(*name)).count();
    let unchanged_count = common_count.saturating_sub(changed_names.len());

    let mut truncated = truncated_a || truncated_b;
    let mut text_budget = MAX_DIFF_TEXT_ENTRIES;

    let mut added = Vec::new();
    for name in added_names {
        let size_after = meta_b.get(&name).map(|(size, _)| *size);
        let looks_text = looks_like_text_name(&name);
        let mut is_text = looks_text;
        let mut content_after = None;
        if looks_text {
            if text_budget > 0 {
                text_budget -= 1;
                let (detected, content) = read_entry_preview(&mut archive_b, &name);
                is_text = detected;
                content_after = content;
            } else {
                truncated = true;
            }
        }
        added.push(JarDiffEntry {
            name,
            size_before: None,
            size_after,
            is_text,
            content_before: None,
            content_after,
        });
    }

    let mut removed = Vec::new();
    for name in removed_names {
        let size_before = meta_a.get(&name).map(|(size, _)| *size);
        let looks_text = looks_like_text_name(&name);
        let mut is_text = looks_text;
        let mut content_before = None;
        if looks_text {
            if text_budget > 0 {
                text_budget -= 1;
                let (detected, content) = read_entry_preview(&mut archive_a, &name);
                is_text = detected;
                content_before = content;
            } else {
                truncated = true;
            }
        }
        removed.push(JarDiffEntry {
            name,
            size_before,
            size_after: None,
            is_text,
            content_before,
            content_after: None,
        });
    }

    let mut changed = Vec::new();
    for name in changed_names {
        let size_before = meta_a.get(&name).map(|(size, _)| *size);
        let size_after = meta_b.get(&name).map(|(size, _)| *size);
        let looks_text = looks_like_text_name(&name);
        let mut is_text = looks_text;
        let mut content_before = None;
        let mut content_after = None;
        if looks_text {
            if text_budget > 0 {
                text_budget -= 1;
                let (detected_a, before) = read_entry_preview(&mut archive_a, &name);
                let (detected_b, after) = read_entry_preview(&mut archive_b, &name);
                is_text = detected_a || detected_b;
                content_before = before;
                content_after = after;
            } else {
                truncated = true;
            }
        }
        changed.push(JarDiffEntry {
            name,
            size_before,
            size_after,
            is_text,
            content_before,
            content_after,
        });
    }

    Ok(JarArchiveDiff {
        path_a: target_a.to_string_lossy().to_string(),
        path_b: target_b.to_string_lossy().to_string(),
        added,
        removed,
        changed,
        unchanged_count,
        truncated,
    })
}

/// 对比两个归档：列出新增、移除、内容变化与未变化的条目；文本条目附带有限内容用于 diff。
#[tauri::command]
pub async fn diff_jar_archives(
    app: AppHandle,
    path: String,
    other_path: String,
) -> AppResult<JarArchiveDiff> {
    app_logger::log_info(
        &app,
        "jar.diff.start",
        format!("path={}, other_path={}", path, other_path),
    );
    let task_path = path.clone();
    let task_other = other_path.clone();
    let result = blocking::run(move || diff_jar_archives_sync(&task_path, &task_other)).await;
    match &result {
        Ok(diff) => app_logger::log_info(
            &app,
            "jar.diff.done",
            format!(
                "added={}, removed={}, changed={}, unchanged={}",
                diff.added.len(),
                diff.removed.len(),
                diff.changed.len(),
                diff.unchanged_count
            ),
        ),
        Err(error) => app_logger::log_error(&app, "jar.diff.failed", format!("error={}", error)),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{ensure_entry_editable_size, is_valid_backup_file_name, MAX_ENTRY_BYTES};

    #[test]
    fn accepts_well_formed_backup_names() {
        assert!(is_valid_backup_file_name(
            "app.jar",
            "app.jar.bak-20261020-153045123"
        ));
        assert!(is_valid_backup_file_name(
            "app.jar",
            "app.jar.bak-20261020-153045123-3"
        ));
    }

    #[test]
    fn rejects_lookalike_backup_names() {
        assert!(!is_valid_backup_file_name(
            "app.jar",
            "app.jar.bak-notes.txt"
        ));
        assert!(!is_valid_backup_file_name(
            "app.jar",
            "app.jar.bak-20261020-153045123-0"
        ));
        assert!(!is_valid_backup_file_name(
            "app.jar",
            "app.jar.bak-20261020-15304512"
        ));
        assert!(!is_valid_backup_file_name(
            "app.jar",
            "other.jar.bak-20261020-153045123"
        ));
    }

    #[test]
    fn rejects_editing_entry_beyond_read_limit() {
        let error = ensure_entry_editable_size("application.yml", MAX_ENTRY_BYTES + 1)
            .expect_err("超过读取上限的条目必须拒绝写回");
        assert!(error.contains("不支持在线编辑保存"));
    }

    #[test]
    fn allows_editing_entry_at_or_below_read_limit() {
        assert!(ensure_entry_editable_size("application.yml", MAX_ENTRY_BYTES).is_ok());
        assert!(ensure_entry_editable_size("application.yml", 128).is_ok());
    }
}

#[cfg(test)]
mod diff_tests {
    use super::diff_jar_archives_sync;
    use std::fs::File;
    use std::io::Write;
    use std::path::Path;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn write_zip(path: &Path, entries: &[(&str, &str)]) {
        let file = File::create(path).expect("create zip");
        let mut writer = ZipWriter::new(file);
        for (name, content) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .expect("start file");
            writer.write_all(content.as_bytes()).expect("write content");
        }
        writer.finish().expect("finish zip");
    }

    #[test]
    fn compares_added_removed_changed_entries() {
        let dir = std::env::temp_dir().join(format!("pf-jar-diff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path_a = dir.join("a.jar");
        let path_b = dir.join("b.jar");
        write_zip(
            &path_a,
            &[
                ("keep.txt", "same"),
                ("conf/config.yml", "a: 1\n"),
                ("removed.txt", "gone"),
            ],
        );
        write_zip(
            &path_b,
            &[
                ("keep.txt", "same"),
                ("conf/config.yml", "a: 2\n"),
                ("added.txt", "new"),
            ],
        );

        let diff = diff_jar_archives_sync(
            &path_a.to_string_lossy(),
            &path_b.to_string_lossy(),
        )
        .expect("diff archives");

        assert_eq!(diff.added.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["added.txt"]);
        assert_eq!(diff.removed.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["removed.txt"]);
        assert_eq!(diff.changed.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["conf/config.yml"]);
        assert_eq!(diff.unchanged_count, 1);
        let changed = &diff.changed[0];
        assert!(changed.is_text);
        assert_eq!(changed.content_before.as_deref(), Some("a: 1\n"));
        assert_eq!(changed.content_after.as_deref(), Some("a: 2\n"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
