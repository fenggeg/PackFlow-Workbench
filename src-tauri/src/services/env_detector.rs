use crate::models::environment::{
    BuildEnvironment, EnvironmentSettings, EnvironmentSource, EnvironmentStatus, JdkEntry,
    JdkRequirement,
};
use crate::services::job_object::JobObject;
use crate::services::process_utils::CREATE_NO_WINDOW;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 外部命令（where / -version）单次探测的超时上限。
/// 之前没有超时，网络盘上的 java.exe 或卡死的 mvn.cmd 会永久占用一个 blocking 线程。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// 探测结果缓存：环境检测会在切换项目、保存设置、刷新时被反复调用，
/// 每次都跑 6 次子进程明显拖慢响应。命中缓存可跳过子进程开销。
static COMMAND_CACHE: Lazy<Mutex<HashMap<String, Option<String>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// 清空探测缓存，用于「刷新环境」这类必须拿到最新结果的场景
pub fn clear_command_cache() {
    if let Ok(mut cache) = COMMAND_CACHE.lock() {
        cache.clear();
    }
}

pub fn detect_environment(
    root_path: &str,
    settings: EnvironmentSettings,
    jdk_requirement: Option<JdkRequirement>,
) -> BuildEnvironment {
    let mut errors = Vec::new();
    // 环境方案按项目绑定：未绑定的项目一律自动识别，不继承其他项目的手动选择
    let active_profile = resolve_active_profile(root_path, &settings);
    let (java_home, java_path, java_source, matched_jdk_id) = resolve_java_with_registry(
        active_profile.and_then(|profile| profile.java_home.as_deref()),
        &settings.jdk_registry,
        jdk_requirement.as_ref(),
    );
    let java_version = java_path
        .as_deref()
        .and_then(|path| run_version(path, &["-version"]))
        .or_else(|| run_version("java", &["-version"]));

    if java_home.is_none() && java_path.is_none() {
        errors.push("未识别到 JDK，请设置 JAVA_HOME 或手工指定 JDK 路径。".to_string());
    }
    if java_version.is_none() {
        errors.push("无法执行 java -version，请检查 JDK 是否可用。".to_string());
    }

    let (maven_path, maven_source) =
        resolve_maven(active_profile.and_then(|profile| profile.maven_home.as_deref()));
    let maven_home = maven_path
        .as_deref()
        .and_then(|path| maven_home_from_path(&PathBuf::from(path)))
        .or_else(|| active_profile.and_then(|profile| profile.maven_home.clone()));
    let maven_version = maven_path
        .as_deref()
        .and_then(|path| run_version(path, &["-version"]))
        .or_else(|| run_version("mvn.cmd", &["-version"]));

    if maven_path.is_none() {
        errors.push("未识别到 Maven，请安装 Maven 或手工指定 mvn.cmd 路径。".to_string());
    }
    if maven_version.is_none() {
        errors.push("无法执行 mvn -version，请检查 Maven 是否可用。".to_string());
    }

    let wrapper_path =
        (!root_path.trim().is_empty()).then(|| PathBuf::from(root_path).join("mvnw.cmd"));
    let has_maven_wrapper = wrapper_path.as_ref().is_some_and(|path| path.exists());
    let wrapper_source = if has_maven_wrapper {
        EnvironmentSource::Wrapper
    } else {
        EnvironmentSource::Missing
    };
    let use_maven_wrapper = active_profile.is_some_and(|profile| profile.use_maven_wrapper);
    if use_maven_wrapper && !has_maven_wrapper {
        errors.push("已启用 Maven Wrapper，但项目根目录未发现 mvnw.cmd。".to_string());
    }

    let (settings_xml_path, settings_xml_source) = detect_settings_xml(
        active_profile.and_then(|profile| profile.settings_xml_path.as_deref()),
        maven_path.as_deref(),
        maven_home.as_deref(),
    );
    let (local_repo_path, local_repo_source) = detect_local_repo(
        active_profile.and_then(|profile| profile.local_repo_path.as_deref()),
        settings_xml_path.as_deref(),
        maven_path.as_deref(),
        maven_home.as_deref(),
    );
    let (git_path, git_source) = first_where("git")
        .map(|path| (Some(path), EnvironmentSource::Auto))
        .unwrap_or((None, EnvironmentSource::Missing));
    let git_version = git_path
        .as_deref()
        .and_then(|path| run_version(path, &["--version"]));

    if git_path.is_none() {
        errors.push("未识别到 Git，Git 状态与分支操作将不可用。".to_string());
    }

    let status = environment_status(&errors);

    BuildEnvironment {
        java_home,
        java_version,
        java_path,
        java_source,
        maven_home,
        maven_version,
        maven_path,
        maven_source,
        settings_xml_path,
        settings_xml_source,
        local_repo_path,
        local_repo_source,
        has_maven_wrapper,
        maven_wrapper_path: wrapper_path
            .filter(|_| has_maven_wrapper)
            .map(path_to_string),
        use_maven_wrapper: use_maven_wrapper && has_maven_wrapper,
        wrapper_source,
        git_path,
        git_version,
        git_source,
        status,
        errors,
        project_jdk_requirement: jdk_requirement,
        available_jdks: settings.jdk_registry,
        matched_jdk_id,
    }
}

/// 解析当前生效的环境方案：仅使用 project_profile_bindings 中的项目专属绑定。
/// 未绑定项目返回 None（走自动识别），避免把某个项目的手动设置泄漏给新项目。
fn resolve_active_profile<'a>(
    root_path: &str,
    settings: &'a EnvironmentSettings,
) -> Option<&'a crate::models::environment::EnvironmentProfile> {
    let trimmed = root_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    // key 先规范化再比较：
    // 否则「D:\repo\」与「D:/repo」、「d:\repo」会视为不同项目，绑定静默失效。
    let key = normalize_project_key(trimmed);
    let profile_id = settings
        .project_profile_bindings
        .iter()
        .find(|(path, _)| normalize_project_key(path).eq_ignore_ascii_case(&key))
        .map(|(_, id)| id.clone())?;
    settings
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
}

/// 项目路径 key 规范化：统一分隔符方向、去掉结尾分隔符，便于大小写不敏感比较
pub fn normalize_project_key(path: &str) -> String {
    let normalized = path.trim().replace('/', "\\");
    normalized.trim_end_matches('\\').to_string()
}

/// 自动识别 JDK：Scoop 安装优先，其次注册表默认、JAVA_HOME、PATH。
fn resolve_java_from_system() -> Option<(String, String)> {
    if let Ok(java_home) = env::var("JAVA_HOME") {
        let value = java_home.trim();
        if !value.is_empty() {
            if let Some((home, java_exe)) = normalize_java_path(PathBuf::from(value)) {
                return Some((path_to_string(home), path_to_string(java_exe)));
            }
        }
    }
    first_where("java")
        .and_then(|path| normalize_java_path(PathBuf::from(path)))
        .map(|(home, java_exe)| (path_to_string(home), path_to_string(java_exe)))
}

/// 扩展的 JDK 解析：profile.javaHome → Scoop 自动识别 → registry 匹配 → registry 默认 → JAVA_HOME → PATH → Missing
fn resolve_java_with_registry(
    saved: Option<&str>,
    registry: &[JdkEntry],
    jdk_requirement: Option<&JdkRequirement>,
) -> (Option<String>, Option<String>, EnvironmentSource, Option<String>) {
    // 1. 项目 profile 中手工指定的 JDK 永远最优先
    if let Some(saved) = saved {
        if let Some((home, java_exe)) = normalize_java_path(PathBuf::from(saved)) {
            return (
                Some(path_to_string(home)),
                Some(path_to_string(java_exe)),
                EnvironmentSource::Manual,
                None,
            );
        }
    }

    // 2. 自动识别：优先使用 Scoop 中安装的 JDK
    let scoop_jdks = scoop_jdk_candidates();
    let required_major = jdk_requirement.and_then(|requirement| requirement.resolved_major);

    if let Some(required) = required_major {
        // 2a. 有 JDK 需求时，先找满足要求的 Scoop JDK
        if let Some(candidate) = select_scoop_jdk_for_major(&scoop_jdks, required) {
            let matched_jdk_id = registry_id_for_path(registry, &candidate.home);
            return (
                Some(candidate.home.clone()),
                Some(candidate.java_exe.clone()),
                EnvironmentSource::Auto,
                matched_jdk_id,
            );
        }
        // 2b. Scoop 未命中需求时，再按注册表匹配
        if let Some(requirement) = jdk_requirement {
            if let Some(matched) = match_jdk_for_requirement(requirement, registry) {
                if let Some((jdk_home, java_exe)) = resolve_jdk_entry_path(&matched) {
                    return (
                        Some(jdk_home),
                        Some(java_exe),
                        EnvironmentSource::Auto,
                        Some(matched.id.clone()),
                    );
                }
            }
        }
    } else if let Some(candidate) = scoop_jdks.first() {
        // 2c. 无 JDK 需求时，Scoop JDK 直接优先于注册表默认 / JAVA_HOME / PATH
        let matched_jdk_id = registry_id_for_path(registry, &candidate.home);
        return (
            Some(candidate.home.clone()),
            Some(candidate.java_exe.clone()),
            EnvironmentSource::Auto,
            matched_jdk_id,
        );
    }

    // 3. 使用注册表中的默认 JDK
    if let Some(default_jdk) = registry.iter().find(|entry| entry.is_default) {
        if let Some((jdk_home, java_exe)) = resolve_jdk_entry_path(default_jdk) {
            return (
                Some(jdk_home),
                Some(java_exe),
                EnvironmentSource::Auto,
                Some(default_jdk.id.clone()),
            );
        }
    }

    // 4. 系统 JAVA_HOME → PATH
    if let Some((home, java_exe)) = resolve_java_from_system() {
        return (Some(home), Some(java_exe), EnvironmentSource::Auto, None);
    }

    // 5. 需求版本没有匹配项，但系统里只有 Scoop JDK 时仍优先使用它
    if let Some(candidate) = scoop_jdks.first() {
        let matched_jdk_id = registry_id_for_path(registry, &candidate.home);
        return (
            Some(candidate.home.clone()),
            Some(candidate.java_exe.clone()),
            EnvironmentSource::Auto,
            matched_jdk_id,
        );
    }

    (None, None, EnvironmentSource::Missing, None)
}

/// 根据 JDK 需求从注册表中匹配最佳 JDK
/// 优先级：精确匹配 major_version → 向上兼容（>= requirement 中最小的）
fn match_jdk_for_requirement(requirement: &JdkRequirement, registry: &[JdkEntry]) -> Option<JdkEntry> {
    let required_major = requirement.resolved_major?;

    // 1. 精确匹配
    if let Some(exact) = registry.iter().find(|e| e.major_version == Some(required_major)) {
        return Some(exact.clone());
    }

    // 2. 向上兼容：>= required_major 中最小的
    registry
        .iter()
        .filter(|e| e.major_version.is_some_and(|v| v >= required_major))
        .min_by_key(|e| e.major_version.unwrap_or(u32::MAX))
        .cloned()
}

/// 从 JdkEntry 的 path 解析出 JDK home 和 java.exe 路径
fn resolve_jdk_entry_path(entry: &JdkEntry) -> Option<(String, String)> {
    let jdk_home = PathBuf::from(&entry.path);
    let bin_java = jdk_home.join("bin").join("java.exe");
    if bin_java.exists() {
        return Some((path_to_string(&jdk_home), path_to_string(&bin_java)));
    }
    let direct_java = jdk_home.join("java.exe");
    if direct_java.exists() {
        let home = jdk_home.parent().map(PathBuf::from).unwrap_or(jdk_home.clone());
        return Some((path_to_string(&home), path_to_string(&direct_java)));
    }
    None
}

/// 单个 Scoop JDK 候选
#[derive(Debug, Clone)]
struct ScoopJdkCandidate {
    home: String,
    java_exe: String,
    major: Option<u32>,
}

/// Scoop 的 apps 目录：优先 SCOOP 环境变量，其次 ~/scoop，再考虑全局安装
fn scoop_apps_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(scoop) = env::var("SCOOP") {
        let value = scoop.trim();
        if !value.is_empty() {
            push_scoop_apps_dir(&mut dirs, PathBuf::from(value));
        }
    }
    if let Some(home) = user_home() {
        push_scoop_apps_dir(&mut dirs, home.join("scoop"));
    }
    if let Ok(global) = env::var("SCOOP_GLOBAL") {
        let value = global.trim();
        if !value.is_empty() {
            push_scoop_apps_dir(&mut dirs, PathBuf::from(value));
        }
    }
    if let Ok(program_data) = env::var("ProgramData") {
        let value = program_data.trim();
        if !value.is_empty() {
            push_scoop_apps_dir(&mut dirs, PathBuf::from(value).join("scoop"));
        }
    }
    dirs
}

fn push_scoop_apps_dir(dirs: &mut Vec<PathBuf>, root: PathBuf) {
    let apps_dir = if root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("apps"))
    {
        root
    } else {
        root.join("apps")
    };
    if !apps_dir.is_dir() {
        return;
    }
    let key = normalized_path_string(&apps_dir.to_string_lossy());
    if dirs
        .iter()
        .any(|item| normalized_path_string(&item.to_string_lossy()) == key)
    {
        return;
    }
    dirs.push(apps_dir);
}

/// 列出 Scoop apps 下的应用目录，preferred 中的名称排在最前，其余按名称排序
fn sorted_scoop_app_dirs(apps_dir: &Path, preferred: &[&str]) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(apps_dir) else {
        return Vec::new();
    };
    let mut apps: Vec<(usize, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let rank = preferred
                .iter()
                .position(|item| *item == name.as_str())
                .unwrap_or(preferred.len());
            Some((rank, name, path))
        })
        .collect();
    apps.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    apps.into_iter().map(|(_, _, path)| path).collect()
}

fn scoop_jdk_candidates() -> Vec<ScoopJdkCandidate> {
    scoop_jdk_candidates_in(&scoop_apps_dirs())
}

fn scoop_jdk_candidates_in(apps_dirs: &[PathBuf]) -> Vec<ScoopJdkCandidate> {
    let mut candidates = Vec::new();
    let mut seen = Vec::new();
    for apps_dir in apps_dirs {
        for app_dir in sorted_scoop_app_dirs(apps_dir, &["openjdk", "java"]) {
            let current = app_dir.join("current");
            let java_exe = current.join("bin").join("java.exe");
            let javac_exe = current.join("bin").join("javac.exe");
            // 只接受带编译器的 JDK，排除 JRE
            if !java_exe.is_file() || !javac_exe.is_file() {
                continue;
            }
            let key = normalized_path_string(&current.to_string_lossy());
            if seen.contains(&key) {
                continue;
            }
            let home = path_to_string(&current);
            let major = read_jdk_major(&current, &java_exe);
            seen.push(key);
            candidates.push(ScoopJdkCandidate {
                home,
                java_exe: path_to_string(&java_exe),
                major,
            });
        }
    }
    candidates
}

/// 读取 JDK release 文件（失败时回退执行 java -version）判断主版本
fn read_jdk_major(jdk_home: &Path, java_exe: &Path) -> Option<u32> {
    if let Ok(content) = fs::read_to_string(jdk_home.join("release")) {
        for line in content.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("JAVA_VERSION=") {
                let value = value.trim().trim_matches('"');
                if let Some(major) = crate::services::pom_parser::parse_java_major(value) {
                    return Some(major);
                }
            }
        }
    }
    let version = run_version(&path_to_string(java_exe), &["-version"])?;
    let spec = version.split('"').nth(1).unwrap_or(version.as_str());
    crate::services::pom_parser::parse_java_major(spec)
}

fn select_scoop_jdk_for_major(
    candidates: &[ScoopJdkCandidate],
    required_major: u32,
) -> Option<&ScoopJdkCandidate> {
    if let Some(exact) = candidates
        .iter()
        .find(|candidate| candidate.major == Some(required_major))
    {
        return Some(exact);
    }
    candidates
        .iter()
        .filter(|candidate| {
            candidate
                .major
                .is_some_and(|major| major >= required_major)
        })
        .min_by_key(|candidate| candidate.major.unwrap_or(u32::MAX))
}

fn find_scoop_maven() -> Option<String> {
    find_scoop_maven_in(&scoop_apps_dirs())
}

fn find_scoop_maven_in(apps_dirs: &[PathBuf]) -> Option<String> {
    for apps_dir in apps_dirs {
        for app_dir in sorted_scoop_app_dirs(apps_dir, &["maven", "apache-maven"]) {
            let bin_dir = app_dir.join("current").join("bin");
            for name in ["mvn.cmd", "mvn.bat"] {
                let candidate = bin_dir.join(name);
                if candidate.is_file() {
                    return Some(path_to_string(&candidate));
                }
            }
        }
    }
    None
}

fn registry_id_for_path(registry: &[JdkEntry], home: &str) -> Option<String> {
    let target = normalized_path_string(home);
    registry
        .iter()
        .find(|entry| normalized_path_string(&entry.path) == target)
        .map(|entry| entry.id.clone())
}

fn normalized_path_string(path: &str) -> String {
    let normalized = path.trim().replace('/', "\\");
    normalized.trim_end_matches('\\').to_ascii_lowercase()
}

fn normalize_java_path(path: PathBuf) -> Option<(PathBuf, PathBuf)> {
    if path.is_file() {
        let file_name = path.file_name()?.to_str()?;
        if file_name.eq_ignore_ascii_case("java.exe") {
            let home = path.parent()?.parent()?.to_path_buf();
            return Some((home, path));
        }
        return None;
    }

    let direct = path.join("java.exe");
    if direct.exists() {
        let home = path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| path.clone());
        return Some((home, direct));
    }

    let bin_java = path.join("bin").join("java.exe");
    if bin_java.exists() {
        return Some((path, bin_java));
    }

    None
}

fn resolve_maven_path(saved: Option<&str>) -> Option<String> {
    let saved = saved?;
    let path = PathBuf::from(saved);
    if path.is_file() {
        return normalize_maven_executable(path);
    }
    [path.join("mvn.cmd"), path.join("bin").join("mvn.cmd")]
        .into_iter()
        .find(|candidate| candidate.exists())
        .map(path_to_string)
}

fn resolve_maven(saved: Option<&str>) -> (Option<String>, EnvironmentSource) {
    if let Some(path) = resolve_maven_path(saved) {
        return (Some(path), EnvironmentSource::Manual);
    }
    // 自动识别优先使用 Scoop 安装的 Maven
    if let Some(path) = find_scoop_maven() {
        return (Some(path), EnvironmentSource::Auto);
    }
    if let Some(path) = first_maven_on_path() {
        return (Some(path), EnvironmentSource::Auto);
    }
    (None, EnvironmentSource::Missing)
}

fn maven_home_from_path(path: &PathBuf) -> Option<String> {
    let home = if path.is_file() {
        path.parent()
            .and_then(|bin_dir| bin_dir.parent())
            .map(PathBuf::from)
    } else if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
    {
        path.parent().map(PathBuf::from)
    } else {
        Some(path.clone())
    }?;
    Some(path_to_string(home))
}

fn first_maven_on_path() -> Option<String> {
    first_where("mvn.cmd")
        .map(PathBuf::from)
        .and_then(normalize_maven_executable)
        .or_else(|| {
            first_where("mvn")
                .map(PathBuf::from)
                .and_then(normalize_maven_executable)
        })
}

fn normalize_maven_executable(path: PathBuf) -> Option<String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat") {
        return Some(path_to_string(path));
    }

    let cmd_path = path.with_extension("cmd");
    if cmd_path.exists() {
        return Some(path_to_string(cmd_path));
    }

    path.exists().then(|| path_to_string(path))
}

fn detect_settings_xml(
    saved_settings_xml: Option<&str>,
    maven_path: Option<&str>,
    saved_maven_home: Option<&str>,
) -> (Option<String>, EnvironmentSource) {
    if let Some(path) = saved_settings_xml {
        let path = PathBuf::from(path);
        if path.exists() {
            return (Some(path_to_string(path)), EnvironmentSource::Manual);
        }
    }

    if let Some(path) = user_settings_xml() {
        return (Some(path), EnvironmentSource::Auto);
    }
    if let Some(path) =
        saved_maven_home.and_then(|path| maven_home_settings_xml(&PathBuf::from(path)))
    {
        return (Some(path), EnvironmentSource::Auto);
    }
    if let Some(path) = maven_path.and_then(|path| maven_home_settings_xml(&PathBuf::from(path))) {
        return (Some(path), EnvironmentSource::Auto);
    }
    (None, EnvironmentSource::Missing)
}

fn user_settings_xml() -> Option<String> {
    env::var("USERPROFILE")
        .ok()
        .map(|home| PathBuf::from(home).join(".m2").join("settings.xml"))
        .filter(|path| path.exists())
        .map(path_to_string)
}

fn maven_home_settings_xml(path: &PathBuf) -> Option<String> {
    let maven_home = if path.is_file() {
        path.parent()
            .and_then(|bin_dir| bin_dir.parent())
            .map(PathBuf::from)
    } else if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
    {
        path.parent().map(PathBuf::from)
    } else {
        Some(path.clone())
    }?;

    let settings_xml = maven_home.join("conf").join("settings.xml");
    settings_xml.exists().then(|| path_to_string(settings_xml))
}

fn detect_local_repo(
    saved_local_repo: Option<&str>,
    settings_xml_path: Option<&str>,
    maven_path: Option<&str>,
    saved_maven_home: Option<&str>,
) -> (Option<String>, EnvironmentSource) {
    if let Some(path) = saved_local_repo {
        let path = path.trim();
        if !path.is_empty() {
            return (
                Some(path_to_string(resolve_maven_path_value(path))),
                EnvironmentSource::Manual,
            );
        }
    }

    for settings_path in
        local_repo_settings_candidates(settings_xml_path, maven_path, saved_maven_home)
    {
        if let Some(path) = detect_local_repository_from_settings(&settings_path) {
            return (Some(path), EnvironmentSource::Auto);
        }
    }

    let default_repo = user_m2_path().join("repository");
    if default_repo.exists() {
        return (Some(path_to_string(default_repo)), EnvironmentSource::Auto);
    }

    (
        Some(path_to_string(default_repo)),
        EnvironmentSource::Missing,
    )
}

fn local_repo_settings_candidates(
    settings_xml_path: Option<&str>,
    maven_path: Option<&str>,
    saved_maven_home: Option<&str>,
) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(path) = settings_xml_path {
        push_unique_path(&mut candidates, path.to_string());
    }
    if let Some(path) =
        saved_maven_home.and_then(|path| maven_home_settings_xml(&PathBuf::from(path)))
    {
        push_unique_path(&mut candidates, path);
    }
    if let Some(path) = maven_path.and_then(|path| maven_home_settings_xml(&PathBuf::from(path))) {
        push_unique_path(&mut candidates, path);
    }
    candidates
}

fn push_unique_path(paths: &mut Vec<String>, path: String) {
    if !paths.iter().any(|item| item.eq_ignore_ascii_case(&path)) {
        paths.push(path);
    }
}

fn detect_local_repository_from_settings(settings_xml_path: &str) -> Option<String> {
    let content = fs::read_to_string(settings_xml_path).ok()?;
    extract_local_repository(&content).map(|value| path_to_string(resolve_maven_path_value(&value)))
}

fn extract_local_repository(content: &str) -> Option<String> {
    let document = roxmltree::Document::parse(content).ok()?;
    let value = document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "localRepository")?
        .text()?
        .trim();

    (!value.is_empty()).then(|| value.to_string())
}

fn resolve_maven_path_value(value: &str) -> PathBuf {
    let expanded = expand_maven_path_value(value.trim());
    if expanded == "~" {
        return user_home().unwrap_or_else(|| PathBuf::from(expanded));
    }
    if let Some(rest) = expanded
        .strip_prefix("~/")
        .or_else(|| expanded.strip_prefix("~\\"))
    {
        if let Some(home) = user_home() {
            return home.join(rest);
        }
    }
    PathBuf::from(expanded)
}

fn expand_maven_path_value(value: &str) -> String {
    let mut result = value.to_string();
    if let Some(home) = user_home() {
        let home = home.to_string_lossy();
        result = result.replace("${user.home}", &home);
    }

    for (name, value) in env::vars() {
        result = result.replace(&format!("${{env.{}}}", name), &value);
        result = result.replace(&format!("${{{}}}", name), &value);
    }

    result
}

fn user_home() -> Option<PathBuf> {
    env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .ok()
        .filter(|home| !home.trim().is_empty())
        .map(PathBuf::from)
}

fn user_m2_path() -> PathBuf {
    user_home()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".m2")
}

fn environment_status(errors: &[String]) -> EnvironmentStatus {
    if errors
        .iter()
        .any(|error| error.contains("JDK") || error.contains("Maven"))
    {
        return EnvironmentStatus::Error;
    }
    if errors.is_empty() {
        EnvironmentStatus::Ok
    } else {
        EnvironmentStatus::Warning
    }
}

fn first_where(program: &str) -> Option<String> {
    let cache_key = format!("where:{}", program);
    if let Ok(cache) = COMMAND_CACHE.lock() {
        if let Some(cached) = cache.get(&cache_key) {
            return cached.clone();
        }
    }

    let result = run_command_capture("cmd", &["/C", "where", program]).and_then(|(success, output)| {
        if success {
            output
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(ToOwned::to_owned)
        } else {
            None
        }
    });

    if let Ok(mut cache) = COMMAND_CACHE.lock() {
        cache.insert(cache_key, result.clone());
    }
    result
}

fn run_version(program: &str, args: &[&str]) -> Option<String> {
    let cache_key = format!("version:{} {}", program, args.join(" "));
    if let Ok(cache) = COMMAND_CACHE.lock() {
        if let Some(cached) = cache.get(&cache_key) {
            return cached.clone();
        }
    }

    let result = run_command_capture(program, args).and_then(|(_, output)| {
        output
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(ToOwned::to_owned)
    });

    if let Ok(mut cache) = COMMAND_CACHE.lock() {
        cache.insert(cache_key, result.clone());
    }
    result
}

/// 带超时地执行外部命令并读取合并输出（stdout + stderr）。
/// 管道在独立线程读取，避免输出较多时子进程写满管道而卡死。
/// 供 jdk_scanner 等模块复用：所有外部探测都必须有超时，
/// 否则网络盘上的坏 JDK 会永久占住一个 blocking 线程。
pub fn run_command_capture(program: &str, args: &[&str]) -> Option<(bool, String)> {
    let mut command = build_command(program, args);
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    let mut child = command.spawn().ok()?;
    // `.cmd/.bat` 会经 cmd.exe 再派生 java/mvn 等孙进程；挂入 Job 才能在超时时整树回收，
    // 否则只 kill cmd.exe 会留下孤儿 JVM 并占住管道读取线程
    let job = JobObject::attach_child(&child);
    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;

    let stdout_handle = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut buffer);
        buffer
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stderr, &mut buffer);
        buffer
    });

    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_child_tree(job.as_ref(), &mut child);
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                terminate_child_tree(job.as_ref(), &mut child);
                break None;
            }
        }
    }?;
    // 正常结束时也关闭 Job 句柄（KILL_ON_JOB_CLOSE），防止遗留后台孙进程
    drop(job);

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&stdout_bytes),
        String::from_utf8_lossy(&stderr_bytes)
    );
    Some((status.success(), combined))
}

fn terminate_child_tree(job: Option<&JobObject>, child: &mut Child) {
    // 优先按 Job 整树终止（覆盖 cmd.exe 派生的 mvn/java 等后代）
    if let Some(job) = job {
        let _ = job.terminate(1);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn build_command(program: &str, args: &[&str]) -> Command {
    let mut command = if is_windows_script(program) {
        let mut command = Command::new("cmd");
        command.arg("/C").arg(program);
        command
    } else {
        Command::new(program)
    };
    command.args(args);
    command
}

fn is_windows_script(program: &str) -> bool {
    let extension = PathBuf::from(program)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    extension == "cmd" || extension == "bat"
}

/// 公共版本检测接口，供其他模块调用
pub fn run_version_public(program: &str, args: &[&str]) -> Option<String> {
    run_version(program, args)
}

fn path_to_string(path: impl Into<PathBuf>) -> String {
    path.into().to_string_lossy().replace('/', "\\")
}

#[cfg(test)]
mod tests {
    use super::{
        extract_local_repository, find_scoop_maven_in, resolve_active_profile,
        run_command_capture, scoop_jdk_candidates_in, select_scoop_jdk_for_major,
    };
    use crate::models::environment::{EnvironmentProfile, EnvironmentSettings};
    use std::collections::HashMap;
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = env::temp_dir().join(format!(
                "packflow-env-test-{}",
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&dir).expect("创建测试临时目录");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("创建测试父目录");
        }
        fs::write(path, content).expect("写入测试文件");
    }

    fn create_scoop_jdk(apps_dir: &Path, app_name: &str, major: u32, with_javac: bool) {
        let current = apps_dir.join(app_name).join("current");
        write_file(&current.join("bin").join("java.exe"), "");
        if with_javac {
            write_file(&current.join("bin").join("javac.exe"), "");
        }
        write_file(
            &current.join("release"),
            &format!("JAVA_VERSION=\"{}.0.1\"\n", major),
        );
    }

    fn create_scoop_maven(apps_dir: &Path, app_name: &str) {
        write_file(
            &apps_dir.join(app_name).join("current").join("bin").join("mvn.cmd"),
            "@echo off\r\n",
        );
    }

    #[test]
    fn resolve_active_profile_only_uses_project_binding() {
        let mut bindings = HashMap::new();
        bindings.insert("D:\\repo\\a".to_string(), "p-a".to_string());
        let settings = EnvironmentSettings {
            profiles: vec![EnvironmentProfile {
                id: "p-a".to_string(),
                name: "A".to_string(),
                java_home: Some("C:\\jdk\\17".to_string()),
                ..Default::default()
            }],
            project_profile_bindings: bindings,
            ..Default::default()
        };

        // 路径规范化后能命中已绑定项目
        assert_eq!(
            resolve_active_profile("D:/repo/a/", &settings).map(|profile| profile.id.as_str()),
            Some("p-a")
        );
        // 未绑定的新项目不能继承其他项目的方案
        assert!(resolve_active_profile("D:/repo/new", &settings).is_none());
        assert!(resolve_active_profile("", &settings).is_none());
    }

    #[test]
    fn scoop_jdk_candidates_prefer_openjdk_and_match_requirement() {
        let temp = TempDir::new();
        let apps_dir = temp.path().join("apps");
        create_scoop_jdk(&apps_dir, "java", 21, true);
        create_scoop_jdk(&apps_dir, "openjdk", 17, true);
        create_scoop_jdk(&apps_dir, "temurin8", 8, true);
        // 只有 java.exe 的 JRE 不算 JDK
        create_scoop_jdk(&apps_dir, "jreonly", 21, false);

        let candidates = scoop_jdk_candidates_in(&[apps_dir]);
        assert_eq!(candidates.len(), 3);
        assert!(candidates[0].home.ends_with("\\openjdk\\current"));
        assert_eq!(candidates[0].major, Some(17));

        assert_eq!(
            select_scoop_jdk_for_major(&candidates, 8).and_then(|item| item.major),
            Some(8)
        );
        // 向上兼容：>= 11 中最小的
        assert_eq!(
            select_scoop_jdk_for_major(&candidates, 11).and_then(|item| item.major),
            Some(17)
        );
        assert!(select_scoop_jdk_for_major(&candidates, 22).is_none());
    }

    #[test]
    fn finds_scoop_maven_cmd() {
        let temp = TempDir::new();
        let apps_dir = temp.path().join("apps");
        create_scoop_maven(&apps_dir, "apache-maven");
        create_scoop_maven(&apps_dir, "maven");
        // 没有 bin/mvn.cmd 的应用目录应被忽略
        fs::create_dir_all(apps_dir.join("other").join("current").join("bin"))
            .expect("创建无关应用目录");

        let found = find_scoop_maven_in(&[apps_dir]).expect("应找到 Scoop Maven");
        assert!(found.ends_with("\\maven\\current\\bin\\mvn.cmd"));
    }

    #[test]
    fn run_command_capture_returns_output_for_quick_command() {
        let result = run_command_capture("cmd.exe", &["/C", "echo", "hello-packflow"]);
        let (success, output) = result.expect("cmd /C echo 应当返回输出");
        assert!(success);
        assert!(output.contains("hello-packflow"));
    }

    #[test]
    fn extracts_local_repository_with_namespace() {
        let xml = r#"
            <settings xmlns="http://maven.apache.org/SETTINGS/1.0.0">
              <localRepository>D:\maven-repo</localRepository>
            </settings>
        "#;

        assert_eq!(
            extract_local_repository(xml),
            Some("D:\\maven-repo".to_string())
        );
    }

    #[test]
    fn ignores_blank_local_repository() {
        let xml = r#"
            <settings>
              <localRepository>   </localRepository>
            </settings>
        "#;

        assert_eq!(extract_local_repository(xml), None);
    }

    #[test]
    fn extracts_local_repository_with_comments_and_whitespace() {
        let xml = r#"
            <settings>
              <!-- 本地仓库 -->
              <localRepository>
                ${user.home}/repo
              </localRepository>
            </settings>
        "#;

        assert_eq!(
            extract_local_repository(xml),
            Some("${user.home}/repo".to_string())
        );
    }
}
