use crate::error::{to_user_error, AppResult};
use crate::models::dependency::{DependencyConflict, DependencyConflictResult, ModuleConflictResult};
use crate::services::job_object::JobObject;
use crate::services::process_utils::CREATE_NO_WINDOW;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// 一次 dependency:tree 全量扫描的超时上限。
/// 大项目或依赖未缓存时可能跑很久，没有上限会永久占用一个 blocking 线程。
const SCAN_TIMEOUT: Duration = Duration::from_secs(600);

/// 单次扫描的取消句柄：取消位 + 进程 pid + 进程树 Job 句柄。
/// 之前是全局静态（取消位/pid 各一个），并发扫描会互相误伤；
/// 现在每次扫描持有自己的句柄，取消命令只作用于当前注册的那一次。
struct ScanHandle {
    cancelled: AtomicBool,
    pid: AtomicU32,
    /// 归本次扫描所有的 Job 对象：取消/超时从这里整树终止，
    /// 不依赖 taskkill 是否成功；ScanHandle 释放时关闭句柄兜底
    job: Mutex<Option<JobObject>>,
}

impl ScanHandle {
    /// 整树终止扫描进程：优先 Job Object，失败时退回 taskkill /PID /T /F。
    fn terminate_tree(&self) -> bool {
        let job_terminated = {
            let job = match self.job.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            job.as_ref().is_some_and(|job| job.terminate(1).is_ok())
        };
        if job_terminated {
            return true;
        }
        let pid = self.pid.load(Ordering::SeqCst);
        if pid == 0 {
            false
        } else {
            kill_pid(pid)
        }
    }
}

/// 当前活跃扫描（None 表示没有在扫描）。
static ACTIVE_SCAN: Mutex<Option<std::sync::Arc<ScanHandle>>> = Mutex::new(None);

/// 扫描退出时的清理守卫：
/// - 让看门狗线程立即退出（通道断开），不再空睡 600 秒；
/// - 把活跃扫描标记清掉，防止迟到的取消/超时杀死已被复用的 pid。
struct ActiveScanGuard {
    handle: std::sync::Arc<ScanHandle>,
    _timeout_tx: std::sync::mpsc::Sender<()>,
}

impl Drop for ActiveScanGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE_SCAN.lock() {
            if active
                .as_ref()
                .is_some_and(|current| std::sync::Arc::ptr_eq(current, &self.handle))
            {
                *active = None;
            }
        }
        // _timeout_tx 在此 drop → 看门狗 recv 断开 → 线程立即结束
    }
}

/// 请求中断依赖冲突扫描：直接终止 mvn 进程树，而不是让前端干等。
/// 返回是否真的发出了终止命令。
pub fn cancel_dependency_scan() -> bool {
    let Some(handle) = ACTIVE_SCAN
        .lock()
        .ok()
        .and_then(|active| active.clone())
    else {
        return false;
    };
    handle.cancelled.store(true, Ordering::SeqCst);
    let pid = handle.pid.load(Ordering::SeqCst);
    if pid == 0 {
        return false;
    }
    handle.terminate_tree()
}

fn kill_pid(pid: u32) -> bool {
    Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// 带超时等待子进程退出。
/// 取消/超时路径上不能无条件 `child.wait()`：一旦进程无法终止，
/// 调用线程会永久阻塞在等待上。超时后先尝试直接 kill，再短暂等待，仍不退出则放弃等待。
fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let grace_deadline = Instant::now() + Duration::from_millis(500);
                    while Instant::now() < grace_deadline {
                        match child.try_wait() {
                            Ok(Some(_)) => return true,
                            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                            Err(_) => return false,
                        }
                    }
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return false,
        }
    }
}

/// 进度事件 payload
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictScanProgress {
    pub current_module: String,
    pub scanned_modules: usize,
    pub total_modules: usize,
}

fn detect_maven_exec(root_path: &str) -> String {
    let wrapper = PathBuf::from(root_path).join("mvnw.cmd");
    if wrapper.exists() {
        "mvnw.cmd".to_string()
    } else {
        "mvn.cmd".to_string()
    }
}

/// 在根目录执行一次 `mvn dependency:tree -Dverbose`，流式读取输出，
/// 按模块分段解析冲突，并通过 AppHandle 实时推送进度事件。
pub fn detect_dependency_conflicts(
    root_path: &str,
    app: &AppHandle,
    total_modules_hint: usize,
) -> AppResult<DependencyConflictResult> {
    let exec = detect_maven_exec(root_path);
    let work_dir = PathBuf::from(root_path);

    if !work_dir.exists() {
        return Err(to_user_error(format!("项目目录不存在: {}", work_dir.display())));
    }

    // Maven 输出的模块分隔行只有 artifactId，这里先解析项目建立映射，
    // 才能得到与模块树一致的 module_id（相对路径），并支持同名 artifactId 的多个模块
    let module_candidates = crate::services::pom_parser::parse_maven_project(root_path)
        .map(|project| collect_module_candidates(&project))
        .unwrap_or_default();
    let mut used_module_ids: HashSet<String> = HashSet::new();

    let mut cmd = Command::new("cmd");
    cmd.arg("/C")
        .arg(&exec)
        .arg("dependency:tree")
        .arg("-Dverbose=true")
        .arg("-DoutputType=text")
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(&work_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| to_user_error(format!("无法启动 dependency:tree: {}", e)))?;
    let scan_pid = child.id();
    // 把 cmd.exe 及后续派生的 mvn/java 放入同一个 Job，取消/超时可整树回收
    let job = JobObject::attach_child(&child);
    let handle = std::sync::Arc::new(ScanHandle {
        cancelled: AtomicBool::new(false),
        pid: AtomicU32::new(scan_pid),
        job: Mutex::new(job),
    });
    // 注册为当前活跃扫描；理论上同一时刻只有一次扫描，若前一次还挂着则标记取消并终止
    if let Ok(mut active) = ACTIVE_SCAN.lock() {
        if let Some(previous) = active.take() {
            previous.cancelled.store(true, Ordering::SeqCst);
            previous.terminate_tree();
        }
        *active = Some(handle.clone());
    }
    let guard = ActiveScanGuard {
        handle: handle.clone(),
        _timeout_tx: {
            let (timeout_tx, timeout_rx) = std::sync::mpsc::channel::<()>();
            // 看门狗：超过上限仍未结束就终止进程树。子进程被杀后 stdout 管道会 EOF，
            // 阻塞在读循环的主线程因此能够退出，避免永久占用 blocking 线程。
            // 只在本次扫描仍是当前活跃扫描时才动手，避免误杀后续扫描。
            let watchdog_handle = handle.clone();
            std::thread::spawn(move || {
                match timeout_rx.recv_timeout(SCAN_TIMEOUT) {
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
                let current = ACTIVE_SCAN.lock().ok().and_then(|active| active.clone());
                if let Some(current) = current {
                    if std::sync::Arc::ptr_eq(&current, &watchdog_handle)
                        && !current.cancelled.load(Ordering::SeqCst)
                    {
                        current.cancelled.store(true, Ordering::SeqCst);
                        current.terminate_tree();
                    }
                }
            });
            timeout_tx
        },
    };

    let stdout = child.stdout.take().ok_or_else(|| to_user_error("无法获取 dependency:tree 的标准输出"))?;
    let stderr = child.stderr.take().ok_or_else(|| to_user_error("无法获取 dependency:tree 的标准错误"))?;

    // 后台排空 stderr，避免子进程写满管道缓冲后阻塞
    let stderr_handle = std::thread::spawn(move || {
        let mut lines = Vec::new();
        for line_result in BufReader::new(stderr).lines() {
            if let Ok(l) = line_result {
                lines.push(l);
            }
        }
        lines
    });

    // 流式逐行读取 stdout，按模块分段解析
    let reader = BufReader::new(stdout);
    let mut module_sections: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut section_index: HashMap<String, usize> = HashMap::new();
    let mut current_module_id = String::new();
    let mut scanned_count = 0usize;
    let mut last_progress_emit = Instant::now();

    for line_result in reader.lines() {
        // 用户取消或超时后停止解析剩余输出
        if handle.cancelled.load(Ordering::SeqCst) {
            break;
        }
        let line = match line_result {
            Ok(l) => l,
            Err(_) => continue,
        };

        // 检测模块分隔行: [INFO] --- maven-dependency-plugin:... @ module-artifactId ---
        if let Some(module_name) = extract_module_from_separator(&line) {
            let resolved_module_id =
                resolve_conflict_module_id(&module_name, &module_candidates, &mut used_module_ids);
            if !current_module_id.is_empty() && !resolved_module_id.eq(&current_module_id) {
                scanned_count += 1;
            }
            current_module_id = resolved_module_id;
            if !section_index.contains_key(&current_module_id) {
                let index = module_sections.len();
                module_sections.push((
                    current_module_id.clone(),
                    module_name.clone(),
                    Vec::new(),
                ));
                section_index.insert(current_module_id.clone(), index);
            }

            // 节流：每 500ms 推送一次进度事件，避免高频 emit
            if last_progress_emit.elapsed() >= Duration::from_millis(500) {
                let _ = app.emit("dependency-conflict-progress", ConflictScanProgress {
                    current_module: module_name,
                    scanned_modules: scanned_count,
                    total_modules: total_modules_hint,
                });
                last_progress_emit = std::time::Instant::now();
            }
        }

        if !current_module_id.is_empty() {
            if let Some(&index) = section_index.get(&current_module_id) {
                module_sections[index].2.push(line);
            }
        }
    }

    // 取消/超时优先于其他判定：此时结果不完整，必须明确报错而不是当成「无冲突」
    if handle.cancelled.load(Ordering::SeqCst) {
        // 再兜底终止一次进程树（防止取消命令/看门狗的 taskkill 失败后子进程继续阻塞），
        // 并使用有界等待收尾：绝不无限期卡在 child.wait() 上占用 blocking 线程
        handle.terminate_tree();
        let _ = wait_with_timeout(&mut child, Duration::from_secs(5));
        drop(guard);
        return Err(to_user_error("已取消依赖冲突扫描，结果未生成。"));
    }

    let exit_status = child.wait().map_err(|e| to_user_error(format!("等待 dependency:tree 结束失败: {}", e)))?;
    let stderr_lines = stderr_handle.join().unwrap_or_default();
    drop(guard);

    if !exit_status.success() && module_sections.is_empty() {
        if !stderr_lines.is_empty() {
            return Err(to_user_error(format!("dependency:tree 执行失败:\n{}", stderr_lines.join("\n"))));
        }
        return Err(to_user_error("dependency:tree 执行失败且无输出。"));
    }

    // 非零退出但解析出了部分模块：结果可用但不可信，必须显式告知用户，
    // 否则「扫描失败」会被误读成「没有冲突」。
    let warning = if !exit_status.success() {
        let code = exit_status
            .code()
            .map(|value| value.to_string())
            .unwrap_or_else(|| "未知".to_string());
        Some(format!(
            "dependency:tree 以非零状态退出（退出码 {}），以下结果可能不完整。",
            code
        ))
    } else {
        None
    };

    // 解析每个模块的依赖树，提取冲突并汇总完整依赖快照
    let coord_re = Regex::new(COORD_PATTERN).unwrap();
    let mut module_results = Vec::new();
    let mut snapshot_entries: Vec<crate::models::dependency::DependencySnapshotEntry> = Vec::new();
    let mut snapshot_seen: HashSet<(String, String, String, String)> = HashSet::new();

    for (module_id, artifact_id, lines) in &module_sections {
        let output = lines.join("\n");
        let deps = parse_dep_tree(&output, &coord_re);
        for dep in &deps {
            // 只快照实际选中的依赖版本（忽略被冲突裁决掉的 omitted 项）
            if dep.is_omitted {
                continue;
            }
            let key = (
                module_id.clone(),
                dep.group_id.clone(),
                dep.artifact_id.clone(),
                dep.version.clone(),
            );
            if snapshot_seen.insert(key) {
                snapshot_entries.push(
                    crate::models::dependency::DependencySnapshotEntry {
                        module_id: module_id.clone(),
                        group_id: dep.group_id.clone(),
                        artifact_id: dep.artifact_id.clone(),
                        version: dep.version.clone(),
                    },
                );
            }
        }
        let conflicts = find_conflicts(&deps, module_id);
        if !conflicts.is_empty() {
            module_results.push(ModuleConflictResult {
                module_id: module_id.clone(),
                artifact_id: artifact_id.clone(),
                conflicts,
            });
        }
    }

    let has_conflicts = !module_results.is_empty();

    // 最终进度事件
    let _ = app.emit("dependency-conflict-progress", ConflictScanProgress {
        current_module: String::new(),
        scanned_modules: module_sections.len(),
        total_modules: total_modules_hint,
    });

    Ok(DependencyConflictResult {
        root_path: root_path.to_string(),
        modules: module_results,
        has_conflicts,
        warning,
        snapshot: Some(crate::models::dependency::DependencySnapshot {
            entries: snapshot_entries,
        }),
    })
}

/// 从 Maven dependency:tree 的模块分隔行提取模块名。
/// 格式: [INFO] --- maven-dependency-plugin:3.3.0:tree (default-cli) @ my-module ---
fn extract_module_from_separator(line: &str) -> Option<String> {
    let line = line.trim();
    if !line.starts_with("[INFO] --- ") {
        return None;
    }
    // 找 @ ... --- 模式
    if let Some(at_pos) = line.find(" @ ") {
        let after_at = &line[at_pos + 3..];
        if let Some(end_pos) = after_at.find(" ---") {
            return Some(after_at[..end_pos].trim().to_string());
        }
        // 也可能是 " --" 两个短横线结尾
        if let Some(end_pos) = after_at.find(" --") {
            return Some(after_at[..end_pos].trim().to_string());
        }
    }
    None
}

/// Maven dependency:tree 输出中单行依赖的坐标正则。
/// 格式: groupId:artifactId:type:version:scope
const COORD_PATTERN: &str =
    r"([\w][\w.-]*):([\w][\w.-]*):([\w][\w.-]*):([\w][\w.-]*):(\w+)";

fn parse_dep_tree(output: &str, coord_re: &Regex) -> Vec<TreeDep> {
    let mut deps = Vec::new();
    let mut path_stack: Vec<String> = Vec::new();

    for raw_line in output.lines() {
        // 只去掉行首空白用于匹配 "[INFO] " 前缀，必须保留前缀之后的缩进：
        // 依赖树层级完全由前导空格/竖线决定，先 trim 会让全空格缩进的分支深度恒为 0
        let Some(content) = raw_line.trim_start().strip_prefix("[INFO] ") else {
            continue;
        };
        let content = content.trim_end();
        if content.is_empty() {
            continue;
        }

        let indent_level = calc_indent_level(content);

        let is_plus_branch = content.contains("+- ");
        let is_backslash_branch = content.contains("\\- ");
        let is_pipe_branch = content.contains("|- ");
        if !is_plus_branch && !is_backslash_branch && !is_pipe_branch {
            continue;
        }
        let after_branch = if is_plus_branch {
            content.splitn(2, "+- ").nth(1)
        } else if is_backslash_branch {
            content.splitn(2, "\\- ").nth(1)
        } else {
            content.splitn(2, "|- ").nth(1)
        };
        let dep_str = match after_branch {
            Some(s) => s.trim(),
            None => continue,
        };
        if dep_str.is_empty() {
            continue;
        }

        let is_omitted = dep_str.starts_with('(') && dep_str.contains("omitted for conflict");
        let is_managed = dep_str.contains("version managed from");

        let clean = if is_omitted {
            dep_str.trim_start_matches('(').split(')').next().unwrap_or(dep_str)
        } else if is_managed {
            dep_str.split(" (version managed from ").next().unwrap_or(dep_str)
        } else if dep_str.contains(" (") && dep_str.ends_with(')') {
            dep_str.split(" (").next().unwrap_or(dep_str)
        } else {
            dep_str
        };

        if let Some(coord) = coord_re.captures(clean) {
            let group_id = coord.get(1).unwrap().as_str().to_string();
            let artifact_id = coord.get(2).unwrap().as_str().to_string();
            let version = coord.get(4).unwrap().as_str().to_string();
            let scope = coord.get(5).unwrap().as_str().to_string();

            if scope == "test" {
                continue;
            }

            let managed_from = if is_managed {
                dep_str.split("version managed from ").nth(1)
                    .map(|s| s.trim_end_matches(')').trim().to_string())
            } else {
                None
            };

            let dep_label = format!("{}:{}", group_id, artifact_id);
            if path_stack.len() > indent_level {
                path_stack.truncate(indent_level);
            }
            let dependency_path = if path_stack.is_empty() {
                dep_label.clone()
            } else {
                format!("{} -> {}", path_stack.join(" -> "), dep_label)
            };

            if !is_omitted {
                if path_stack.len() <= indent_level {
                    path_stack.push(dep_label.clone());
                } else {
                    path_stack[indent_level] = dep_label.clone();
                }
            }

            deps.push(TreeDep {
                group_id,
                artifact_id,
                version,
                is_omitted,
                managed_from,
                dependency_path,
            });
        }
    }
    deps
}

/// 根据 Maven dependency:tree 输出行的缩进计算层级。
fn calc_indent_level(content: &str) -> usize {
    let mut level = 0;
    let chars: Vec<char> = content.chars().collect();
    let mut i = 0;
    while i + 2 < chars.len() {
        let slice: String = chars[i..=i + 2].iter().collect();
        if slice == "|  " || slice == "   " {
            level += 1;
            i += 3;
        } else {
            break;
        }
    }
    level
}

struct TreeDep {
    group_id: String,
    artifact_id: String,
    version: String,
    is_omitted: bool,
    managed_from: Option<String>,
    dependency_path: String,
}

fn find_conflicts(deps: &[TreeDep], module_id: &str) -> Vec<DependencyConflict> {
    let mut by_coord: HashMap<(&str, &str), Vec<&TreeDep>> = HashMap::new();
    for dep in deps {
        by_coord
            .entry((dep.group_id.as_str(), dep.artifact_id.as_str()))
            .or_default()
            .push(dep);
    }

    let mut conflicts = Vec::new();
    for ((g, a), versions) in &by_coord {
        let unique: HashSet<&str> = versions.iter().map(|d| d.version.as_str()).collect();
        if unique.len() <= 1 {
            continue;
        }

        let winner = versions.iter().find(|d| !d.is_omitted).map(|d| &d.version);
        let winner_ver = winner.map(|s| s.as_str()).unwrap_or("");

        for dep in versions {
            if dep.is_omitted {
                let path = if let Some(mf) = &dep.managed_from {
                    format!("{} (managed from {}) via {}", dep.artifact_id, mf, dep.dependency_path)
                } else {
                    dep.dependency_path.clone()
                };
                conflicts.push(DependencyConflict {
                    group_id: g.to_string(),
                    artifact_id: a.to_string(),
                    requested_version: dep.version.clone(),
                    selected_version: winner_ver.to_string(),
                    module_id: module_id.to_string(),
                    dependency_path: format!("{} -> {}", module_id, path),
                });
            }
        }
    }
    conflicts
}

/// 建立 artifactId -> 候选 module_id（相对路径）列表。
/// 项目根聚合模块不在 project.modules 中，统一以 "." 作为它的 module_id。
fn collect_module_candidates(
    project: &crate::models::project::MavenProject,
) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    fn walk(
        modules: &[crate::models::module::MavenModule],
        map: &mut HashMap<String, Vec<String>>,
    ) {
        for module in modules {
            map.entry(module.artifact_id.clone())
                .or_default()
                .push(module.id.clone());
            walk(&module.children, map);
        }
    }
    walk(&project.modules, &mut map);
    let root_candidates = map.entry(project.artifact_id.clone()).or_default();
    if !root_candidates.iter().any(|id| id == ".") {
        root_candidates.push(".".to_string());
    }
    map
}

/// 按输出顺序为模块分隔行的 artifactId 匹配 module_id；
/// 多个模块共用 artifactId 时依次分配尚未使用的候选，无法匹配时退回 artifactId。
fn resolve_conflict_module_id(
    artifact_name: &str,
    candidates: &HashMap<String, Vec<String>>,
    used: &mut HashSet<String>,
) -> String {
    let Some(list) = candidates.get(artifact_name) else {
        return artifact_name.to_string();
    };
    if let Some(module_id) = list.iter().find(|module_id| !used.contains(*module_id)) {
        used.insert(module_id.clone());
        return module_id.clone();
    }
    list.first()
        .cloned()
        .unwrap_or_else(|| artifact_name.to_string())
}

/// 对字符串进行 XML 文本节点转义（& < >）
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
     .replace('<', "&lt;")
     .replace('>', "&gt;")
}

pub fn generate_exclusion_code(group_id: &str, artifact_id: &str) -> String {
    format!(
        "<exclusions>\n    <exclusion>\n        <groupId>{}</groupId>\n        <artifactId>{}</artifactId>\n    </exclusion>\n</exclusions>",
        xml_escape(group_id),
        xml_escape(artifact_id)
    )
}

pub fn generate_bulk_exclusion_code(conflicts: &[DependencyConflict]) -> String {
    let mut seen = HashSet::new();
    let mut lines = Vec::new();
    for c in conflicts {
        let key = (c.group_id.as_str(), c.artifact_id.as_str());
        if seen.insert(key) {
            lines.push(format!(
                "    <exclusion>\n        <groupId>{}</groupId>\n        <artifactId>{}</artifactId>\n    </exclusion>",
                xml_escape(&c.group_id),
                xml_escape(&c.artifact_id)
            ));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!("<!-- 排除依赖冲突 -->\n<exclusions>\n{}\n</exclusions>", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_module_separator() {
        assert_eq!(
            extract_module_from_separator("[INFO] --- maven-dependency-plugin:3.3.0:tree (default-cli) @ my-module ---"),
            Some("my-module".to_string())
        );
        assert_eq!(
            extract_module_from_separator("[INFO] --- dependency:tree @ parent-project ---"),
            Some("parent-project".to_string())
        );
        assert_eq!(
            extract_module_from_separator("[INFO] +- org.slf4j:slf4j-api:jar:1.7.36:compile"),
            None
        );
    }

    #[test]
    fn test_parse_conflict_lines() {
        let coord_re = Regex::new(COORD_PATTERN).unwrap();
        let output = r#"[INFO] --- maven-dependency-plugin:3.3.0:tree (default-cli) @ my-module ---
[INFO] com.example:my-module:jar:1.0.0
[INFO] +- org.slf4j:slf4j-api:jar:1.7.36:compile
[INFO] |  \- (org.slf4j:slf4j-api:jar:1.7.35:compile - omitted for conflict with 1.7.36)
[INFO] \- commons-logging:commons-logging:jar:1.2:compile
[INFO]    \- (commons-logging:commons-logging:jar:1.1.3:compile - omitted for conflict with 1.2)
"#;
        let deps = parse_dep_tree(output, &coord_re);
        assert_eq!(deps.len(), 4);
        let omitted: Vec<&TreeDep> = deps.iter().filter(|d| d.is_omitted).collect();
        assert_eq!(omitted.len(), 2);
        assert_eq!(omitted[0].artifact_id, "slf4j-api");
        assert_eq!(omitted[0].version, "1.7.35");
    }

    #[test]
    fn test_parse_multi_hyphen_group_id() {
        let coord_re = Regex::new(COORD_PATTERN).unwrap();
        let output = r#"[INFO] +- org.codehaus.mojo:build-helper-maven-plugin:maven-plugin:3.3.0:compile
"#;
        let deps = parse_dep_tree(output, &coord_re);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].group_id, "org.codehaus.mojo");
        assert_eq!(deps[0].artifact_id, "build-helper-maven-plugin");
    }

    #[test]
    fn test_parse_managed_versions() {
        let coord_re = Regex::new(COORD_PATTERN).unwrap();
        let output = r#"[INFO] com.example:my-module:jar:1.0.0
[INFO] +- org.springframework:spring-core:jar:5.3.20:compile (version managed from 5.3.18)
"#;
        let deps = parse_dep_tree(output, &coord_re);
        assert_eq!(deps.len(), 1);
        assert!(deps[0].managed_from.is_some());
        assert_eq!(deps[0].managed_from.as_ref().unwrap(), "5.3.18");
    }

    #[test]
    fn test_dependency_path_tracking() {
        let coord_re = Regex::new(COORD_PATTERN).unwrap();
        let output = r#"[INFO] com.example:my-module:jar:1.0.0
[INFO] +- org.springframework.boot:spring-boot-starter:jar:2.7.5:compile
[INFO] |  +- org.springframework.boot:spring-boot-starter-logging:jar:2.7.5:compile
[INFO] |  |  \- (org.slf4j:slf4j-api:jar:1.7.35:compile - omitted for conflict with 1.7.36)
"#;
        let deps = parse_dep_tree(output, &coord_re);
        let omitted: Vec<&TreeDep> = deps.iter().filter(|d| d.is_omitted).collect();
        assert_eq!(omitted.len(), 1);
        assert!(omitted[0].dependency_path.contains("spring-boot-starter"), "path should include parent: {}", omitted[0].dependency_path);
        assert!(omitted[0].dependency_path.contains("spring-boot-starter-logging"), "path should include grandparent: {}", omitted[0].dependency_path);
    }

    #[test]
    fn test_generate_exclusion() {
        let code = generate_exclusion_code("org.slf4j", "slf4j-api");
        assert!(code.contains("<groupId>org.slf4j</groupId>"));
        assert!(code.contains("<artifactId>slf4j-api</artifactId>"));
    }

    #[test]
    fn test_generate_exclusion_xml_escape() {
        let code = generate_exclusion_code("com.foo&bar", "artifact<test>");
        assert!(code.contains("&amp;"), "should escape &");
        assert!(code.contains("&lt;"), "should escape <");
        assert!(code.contains("&gt;"), "should escape >");
    }

    #[test]
    fn test_generate_bulk_exclusion() {
        let conflicts = vec![
            DependencyConflict {
                group_id: "org.slf4j".to_string(),
                artifact_id: "slf4j-api".to_string(),
                requested_version: "1.7.35".to_string(),
                selected_version: "1.7.36".to_string(),
                module_id: "module-a".to_string(),
                dependency_path: "module-a -> slf4j-api".to_string(),
            },
            DependencyConflict {
                group_id: "commons-logging".to_string(),
                artifact_id: "commons-logging".to_string(),
                requested_version: "1.1.3".to_string(),
                selected_version: "1.2".to_string(),
                module_id: "module-a".to_string(),
                dependency_path: "module-a -> commons-logging".to_string(),
            },
        ];
        let code = generate_bulk_exclusion_code(&conflicts);
        assert!(code.contains("org.slf4j"));
        assert!(code.contains("commons-logging"));
    }

    #[test]
    fn test_resolve_conflict_module_id_handles_duplicate_artifacts() {
        let mut candidates = HashMap::new();
        candidates.insert(
            "common".to_string(),
            vec!["mod-a/common".to_string(), "mod-b/common".to_string()],
        );
        let mut used = HashSet::new();
        assert_eq!(
            resolve_conflict_module_id("common", &candidates, &mut used),
            "mod-a/common"
        );
        assert_eq!(
            resolve_conflict_module_id("common", &candidates, &mut used),
            "mod-b/common"
        );
        assert_eq!(
            resolve_conflict_module_id("unknown", &candidates, &mut used),
            "unknown"
        );
    }

    #[test]
    fn test_wait_with_timeout_returns_for_finished_child() {
        let mut child = Command::new("cmd")
            .args(["/C", "exit", "0"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cmd");
        assert!(wait_with_timeout(&mut child, Duration::from_secs(5)));
    }

    #[test]
    fn test_parse_dep_tree_preserves_space_indent_depth() {
        let output = "\
[INFO] +- org.example:lib-a:jar:1.0:compile
[INFO] |  \\- org.example:lib-c:jar:1.0:compile
[INFO] \\- org.example:lib-b:jar:1.0:compile
[INFO]    \\- org.example:lib-d:jar:2.0:compile";
        let coord_re = Regex::new(COORD_PATTERN).unwrap();
        let deps = parse_dep_tree(output, &coord_re);
        let lib_c = deps
            .iter()
            .find(|dep| dep.artifact_id == "lib-c")
            .expect("lib-c parsed");
        assert_eq!(
            lib_c.dependency_path,
            "org.example:lib-a -> org.example:lib-c"
        );
        let lib_d = deps
            .iter()
            .find(|dep| dep.artifact_id == "lib-d")
            .expect("lib-d parsed");
        assert_eq!(
            lib_d.dependency_path,
            "org.example:lib-b -> org.example:lib-d"
        );
    }

    #[test]
    fn test_calc_indent_level() {
        assert_eq!(calc_indent_level("+- com.foo:bar:jar:1.0:compile"), 0);
        assert_eq!(calc_indent_level("|  +- com.foo:bar:jar:1.0:compile"), 1);
        assert_eq!(calc_indent_level("|  |  \\- com.foo:bar:jar:1.0:compile"), 2);
        assert_eq!(calc_indent_level("   +- com.foo:bar:jar:1.0:compile"), 1);
    }

    #[test]
    fn test_xml_escape() {
        assert_eq!(xml_escape("normal"), "normal");
        assert_eq!(xml_escape("a&b"), "a&amp;b");
        assert_eq!(xml_escape("a<b"), "a&lt;b");
        assert_eq!(xml_escape("a>b"), "a&gt;b");
        assert_eq!(xml_escape("a&b<c>d"), "a&amp;b&lt;c&gt;d");
    }
}
