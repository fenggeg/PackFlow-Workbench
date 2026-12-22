use crate::error::{to_user_error, AppResult};
use crate::models::environment::{JdkRequirement, JdkRequirementSource};
use crate::models::module::MavenModule;
use crate::models::project::MavenProject;
use once_cell::sync::Lazy;
use roxmltree::{Document, Node};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

static POM_CACHE: Lazy<Mutex<HashMap<PathBuf, PomCacheEntry>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

struct PomCacheEntry {
    mtime: SystemTime,
    parsed: ParsedPom,
}

#[derive(Debug, Clone)]
pub struct PomDependencyInfo {
    pub parent: Option<(Option<String>, String)>,
    pub child_modules: Vec<String>,
    pub dependencies: Vec<PomDependencyEntry>,
}

#[derive(Debug, Clone)]
pub struct PomDependencyEntry {
    pub group_id: Option<String>,
    pub artifact_id: String,
    pub dependency_type: String,
}

pub fn parse_pom_for_dependency(path: &Path) -> AppResult<PomDependencyInfo> {
    let parsed = parse_pom_file(path)?;
    let parent = parsed.parent.clone();
    let child_modules = parsed.modules.clone();
    let dependencies = parsed
        .dependencies
        .iter()
        .map(|dep| PomDependencyEntry {
            group_id: dep.group_id.clone(),
            artifact_id: dep.artifact_id.clone(),
            dependency_type: dep.scope.clone().unwrap_or_else(|| "compile".to_string()),
        })
        .collect();
    Ok(PomDependencyInfo {
        parent,
        child_modules,
        dependencies,
    })
}

#[derive(Clone)]
struct ParsedPom {
    name: Option<String>,
    group_id: Option<String>,
    artifact_id: String,
    version: Option<String>,
    packaging: Option<String>,
    modules: Vec<String>,
    jdk_requirement: Option<JdkRequirement>,
    parent: Option<(Option<String>, String)>,
    dependencies: Vec<ParsedDependency>,
}

#[derive(Debug, Clone)]
struct ParsedDependency {
    group_id: Option<String>,
    artifact_id: String,
    scope: Option<String>,
}

pub fn parse_maven_project(root_path: &str) -> AppResult<MavenProject> {
    let root = PathBuf::from(root_path);
    if !root.exists() || !root.is_dir() {
        return Err(to_user_error("项目目录不存在或不是有效目录。"));
    }

    let root_pom = root.join("pom.xml");
    if !root_pom.exists() {
        return Err(to_user_error("所选目录下未找到 pom.xml。"));
    }

    let root_pom_data = parse_pom_file(&root_pom)?;
    let mut visited = HashSet::new();
    if let Ok(canonical) = fs::canonicalize(&root_pom) {
        visited.insert(canonical);
    }
    let modules = if root_pom_data.modules.is_empty() {
        vec![root_as_module(&root, &root_pom, &root_pom_data)]
    } else {
        parse_child_modules(&root, &root, &root_pom_data.modules, &mut visited, 0)
    };

    Ok(MavenProject {
        root_path: path_to_string(&root),
        root_pom_path: path_to_string(&root_pom),
        group_id: root_pom_data.group_id,
        artifact_id: root_pom_data.artifact_id,
        version: root_pom_data.version,
        packaging: root_pom_data.packaging,
        modules,
        jdk_requirement: root_pom_data.jdk_requirement,
    })
}

fn root_as_module(root: &Path, root_pom: &Path, parsed: &ParsedPom) -> MavenModule {
    MavenModule {
        id: ".".to_string(),
        name: parsed.name.clone(),
        artifact_id: parsed.artifact_id.clone(),
        group_id: parsed.group_id.clone(),
        version: parsed.version.clone(),
        packaging: parsed.packaging.clone(),
        relative_path: String::new(),
        pom_path: path_to_string(root_pom),
        children: Vec::new(),
        error_message: if root.exists() {
            None
        } else {
            Some("项目目录不存在。".to_string())
        },
    }
}

const MAX_MODULE_DEPTH: usize = 16;

fn parse_child_modules(
    root: &Path,
    parent_dir: &Path,
    modules: &[String],
    visited: &mut HashSet<PathBuf>,
    depth: usize,
) -> Vec<MavenModule> {
    modules
        .iter()
        .map(|module_path| parse_module(root, parent_dir, module_path, visited, depth))
        .collect()
}

fn parse_module(
    root: &Path,
    parent_dir: &Path,
    module_path: &str,
    visited: &mut HashSet<PathBuf>,
    depth: usize,
) -> MavenModule {
    let module_dir = parent_dir.join(module_path);
    let pom_path = module_dir.join("pom.xml");
    let relative_path = relative_path(root, &module_dir);

    if !pom_path.exists() {
        return MavenModule {
            id: relative_path.clone(),
            name: None,
            artifact_id: module_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(module_path)
                .to_string(),
            group_id: None,
            version: None,
            packaging: None,
            relative_path,
            pom_path: path_to_string(&pom_path),
            children: Vec::new(),
            error_message: Some("模块目录下未找到 pom.xml，已保留为异常模块。".to_string()),
        };
    }

    if depth >= MAX_MODULE_DEPTH {
        return MavenModule {
            id: relative_path.clone(),
            name: None,
            artifact_id: module_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(module_path)
                .to_string(),
            group_id: None,
            version: None,
            packaging: None,
            relative_path,
            pom_path: path_to_string(&pom_path),
            children: Vec::new(),
            error_message: Some("模块层级过深，已停止解析。".to_string()),
        };
    }

    if let Ok(canonical) = fs::canonicalize(&pom_path) {
        if !visited.insert(canonical.clone()) {
            return MavenModule {
                id: relative_path.clone(),
                name: None,
                artifact_id: module_dir
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(module_path)
                    .to_string(),
                group_id: None,
                version: None,
                packaging: None,
                relative_path,
                pom_path: path_to_string(&pom_path),
                children: Vec::new(),
                error_message: Some("检测到循环模块引用，已跳过。".to_string()),
            };
        }

        match parse_pom_file(&pom_path) {
            Ok(parsed) => MavenModule {
                id: relative_path.clone(),
                name: parsed.name,
                artifact_id: parsed.artifact_id,
                group_id: parsed.group_id,
                version: parsed.version,
                packaging: parsed.packaging,
                relative_path,
                pom_path: path_to_string(&pom_path),
                children: parse_child_modules(
                    root,
                    &module_dir,
                    &parsed.modules,
                    visited,
                    depth + 1,
                ),
                error_message: None,
            },
            Err(error) => {
                visited.remove(&canonical);
                MavenModule {
                    id: relative_path.clone(),
                    name: None,
                    artifact_id: module_dir
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(module_path)
                        .to_string(),
                    group_id: None,
                    version: None,
                    packaging: None,
                    relative_path,
                    pom_path: path_to_string(&pom_path),
                    children: Vec::new(),
                    error_message: Some(error),
                }
            }
        }
    } else {
        MavenModule {
            id: relative_path.clone(),
            name: None,
            artifact_id: module_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(module_path)
                .to_string(),
            group_id: None,
            version: None,
            packaging: None,
            relative_path,
            pom_path: path_to_string(&pom_path),
            children: Vec::new(),
            error_message: Some("无法规范化模块 POM 路径。".to_string()),
        }
    }
}

fn parse_pom_file(path: &Path) -> AppResult<ParsedPom> {
    let canonical = fs::canonicalize(path).map_err(|error| {
        to_user_error(format!(
            "无法解析 POM 路径 {}：{}",
            path_to_string(path),
            error
        ))
    })?;
    let metadata = fs::metadata(&canonical).map_err(|error| {
        to_user_error(format!(
            "无法读取 POM 元数据 {}：{}",
            path_to_string(path),
            error
        ))
    })?;
    let mtime = metadata.modified().map_err(|error| {
        to_user_error(format!(
            "无法读取 POM 修改时间 {}：{}",
            path_to_string(path),
            error
        ))
    })?;

    {
        let cache = POM_CACHE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = cache.get(&canonical) {
            if entry.mtime == mtime {
                return Ok(entry.parsed.clone());
            }
        }
    }

    let parsed = parse_pom_file_uncached(path)?;

    {
        let mut cache = POM_CACHE.lock().unwrap_or_else(|error| error.into_inner());
        // 简单容量上限，避免长期运行后无限增长
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(
            canonical,
            PomCacheEntry {
                mtime,
                parsed: parsed.clone(),
            },
        );
    }

    Ok(parsed)
}

fn parse_pom_file_uncached(path: &Path) -> AppResult<ParsedPom> {
    let content = fs::read_to_string(path).map_err(|error| {
        to_user_error(format!(
            "无法读取 POM 文件 {}：{}",
            path_to_string(path),
            error
        ))
    })?;
    let document = Document::parse(&content).map_err(|error| {
        to_user_error(format!(
            "无法解析 POM XML {}：{}",
            path_to_string(path),
            error
        ))
    })?;
    let project = document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "project")
        .ok_or_else(|| to_user_error("POM 中缺少 project 根节点。"))?;

    let parent = direct_child(project, "parent");
    let parent_info = parent.and_then(|node| {
        let artifact_id = child_text(node, "artifactId")?;
        Some((child_text(node, "groupId"), artifact_id))
    });
    let group_id = child_text(project, "groupId")
        .or_else(|| parent.and_then(|parent_node| child_text(parent_node, "groupId")));
    let version = child_text(project, "version")
        .or_else(|| parent.and_then(|parent_node| child_text(parent_node, "version")));
    let artifact_id = child_text(project, "artifactId")
        .ok_or_else(|| to_user_error("POM 中缺少 artifactId。"))?;
    let packaging = child_text(project, "packaging").or(Some("jar".to_string()));
    let modules = direct_child(project, "modules")
        .map(|modules_node| {
            modules_node
                .children()
                .filter(|node| node.is_element() && node.tag_name().name() == "module")
                .filter_map(|node| node.text())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let dependencies = direct_child(project, "dependencies")
        .map(|deps_node| {
            deps_node
                .children()
                .filter(|node| node.is_element() && node.tag_name().name() == "dependency")
                .filter_map(|node| {
                    let artifact_id = child_text(node, "artifactId")?;
                    Some(ParsedDependency {
                        group_id: child_text(node, "groupId"),
                        artifact_id,
                        scope: child_text(node, "scope"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(ParsedPom {
        name: child_text(project, "name"),
        group_id,
        artifact_id,
        version,
        packaging,
        modules,
        jdk_requirement: extract_jdk_requirement(&project),
        parent: parent_info,
        dependencies,
    })
}

fn direct_child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|child| child.is_element() && child.tag_name().name() == name)
}

fn child_text<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<String> {
    direct_child(node, name)
        .and_then(|child| child.text())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('/', "\\")
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\")
}

/// 读取 `<properties>` 下的全部属性，用于解析 `${...}` 占位符。
fn read_properties(project: &Node) -> HashMap<String, String> {
    let mut properties = HashMap::new();
    let Some(node) = direct_child(*project, "properties") else {
        return properties;
    };
    for child in node.children().filter(|child| child.is_element()) {
        if let Some(text) = child.text() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                properties.insert(child.tag_name().name().to_string(), trimmed.to_string());
            }
        }
    }
    properties
}

/// 递归解析 `${key}` 占位符（最多 8 层，避免循环引用）。
/// 引用了未定义属性时返回 None，调用方据此跳过该候选值而非返回未解析的占位符。
fn resolve_property_placeholders(
    value: &str,
    properties: &HashMap<String, String>,
) -> Option<String> {
    const MAX_DEPTH: usize = 8;

    fn resolve(value: &str, properties: &HashMap<String, String>, depth: usize) -> Option<String> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut result = String::new();
        let mut rest = value;
        while let Some(start) = rest.find("${") {
            result.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let end = after.find('}')?;
            let key = after[..end].trim();
            let replacement = properties.get(key)?;
            let resolved = resolve(replacement, properties, depth + 1)?;
            result.push_str(&resolved);
            rest = &after[end + 1..];
        }
        result.push_str(rest);
        let resolved = result.trim();
        if resolved.is_empty() {
            None
        } else {
            Some(resolved.to_string())
        }
    }

    resolve(value, properties, 0)
}

/// 从 pom.xml 的 project 节点提取 JDK 版本需求
fn extract_jdk_requirement(project: &Node) -> Option<JdkRequirement> {
    let properties = read_properties(project);
    // 1. 优先查找 <properties> 中的属性
    if let Some(props) = direct_child(*project, "properties") {
        let candidates = [
            ("maven.compiler.release", JdkRequirementSource::MavenCompilerRelease),
            ("maven.compiler.target", JdkRequirementSource::MavenCompilerTarget),
            ("maven.compiler.source", JdkRequirementSource::MavenCompilerSource),
            ("java.version", JdkRequirementSource::JavaVersion),
        ];
        for (tag, source) in &candidates {
            // 常见写法 maven.compiler.target=${java.version}，需要解析后再判断，
            // 未解析的占位符不能作为需求直接返回，否则会跳过 JDK 匹配
            let Some(value) = child_text(props, tag)
                .and_then(|raw| resolve_property_placeholders(&raw, &properties))
            else {
                continue;
            };
            if value.starts_with("${") {
                continue;
            }
            let resolved_major = parse_java_major(&value);
            return Some(JdkRequirement {
                version_spec: value,
                source: source.clone(),
                resolved_major,
            });
        }
    }
    // 2. fallback: <build><plugins><maven-compiler-plugin><configuration>
    extract_from_compiler_plugin(project, &properties)
}

/// 从 maven-compiler-plugin 的 <configuration> 中提取 JDK 需求
fn extract_from_compiler_plugin(
    project: &Node,
    properties: &HashMap<String, String>,
) -> Option<JdkRequirement> {
    let build = direct_child(*project, "build")?;
    let plugins = direct_child(build, "plugins")?;
    for plugin in plugins.children() {
        if !plugin.is_element() || plugin.tag_name().name() != "plugin" {
            continue;
        }
        let artifact_id = child_text(plugin, "artifactId").unwrap_or_default();
        if artifact_id != "maven-compiler-plugin" {
            continue;
        }
        if let Some(config) = direct_child(plugin, "configuration") {
            let candidates = [
                ("release", JdkRequirementSource::MavenCompilerPlugin),
                ("target", JdkRequirementSource::MavenCompilerPlugin),
                ("source", JdkRequirementSource::MavenCompilerPlugin),
            ];
            for (tag, source) in &candidates {
                let Some(value) = child_text(config, tag)
                    .and_then(|raw| resolve_property_placeholders(&raw, properties))
                else {
                    continue;
                };
                // 配置里引用了本 POM 未定义的属性（如父 POM 的 ${java.version}）时跳过
                if value.starts_with("${") {
                    continue;
                }
                let resolved_major = parse_java_major(&value);
                return Some(JdkRequirement {
                    version_spec: value,
                    source: source.clone(),
                    resolved_major,
                });
            }
        }
    }
    None
}

/// 解析 Java 版本规格为主版本号
/// "17" -> Some(17), "1.8" -> Some(8), "1.8.0_392" -> Some(8), "21" -> Some(21)
pub fn parse_java_major(spec: &str) -> Option<u32> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    let parts: Vec<&str> = spec.split('.').collect();
    if parts.is_empty() {
        return None;
    }
    let first: u32 = parts[0].parse().ok()?;
    if first == 1 && parts.len() > 1 {
        // 1.8.0_xxx 形式
        return parts[1].parse().ok();
    }
    Some(first)
}

/// 从 pom.xml 文件路径提取 JDK 需求（公共 API）
pub fn extract_jdk_requirement_from_file(path: &Path) -> AppResult<Option<JdkRequirement>> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("无法读取 pom.xml：{}", e))?;
    let document = Document::parse(&content)
        .map_err(|e| format!("无法解析 pom.xml：{}", e))?;
    let project = document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "project")
        .ok_or_else(|| "POM 中缺少 project 根节点".to_string())?;
    Ok(extract_jdk_requirement(&project))
}

#[cfg(test)]
mod tests {
    use super::{extract_jdk_requirement, resolve_property_placeholders};
    use roxmltree::Document;
    use std::collections::HashMap;

    fn requirement_of(xml: &str) -> Option<super::JdkRequirement> {
        let document = Document::parse(xml).expect("parse pom");
        let project = document
            .descendants()
            .find(|node| node.is_element() && node.tag_name().name() == "project")
            .expect("project node");
        extract_jdk_requirement(&project)
    }

    #[test]
    fn resolves_placeholder_in_compiler_target() {
        let requirement = requirement_of(
            r#"<project>
              <properties>
                <java.version>17</java.version>
                <maven.compiler.target>${java.version}</maven.compiler.target>
              </properties>
            </project>"#,
        )
        .expect("should detect jdk requirement");
        assert_eq!(requirement.version_spec, "17");
        assert_eq!(requirement.resolved_major, Some(17));
    }

    #[test]
    fn skips_unresolved_candidate_and_uses_next_one() {
        let requirement = requirement_of(
            r#"<project>
              <properties>
                <maven.compiler.target>${missing.property}</maven.compiler.target>
                <maven.compiler.source>11</maven.compiler.source>
              </properties>
            </project>"#,
        )
        .expect("should fall back to source");
        assert_eq!(requirement.version_spec, "11");
        assert_eq!(requirement.resolved_major, Some(11));
    }

    #[test]
    fn resolves_compiler_plugin_configuration_placeholder() {
        let requirement = requirement_of(
            r#"<project>
              <properties>
                <java.version>21</java.version>
              </properties>
              <build>
                <plugins>
                  <plugin>
                    <artifactId>maven-compiler-plugin</artifactId>
                    <configuration>
                      <release>${java.version}</release>
                    </configuration>
                  </plugin>
                </plugins>
              </build>
            </project>"#,
        )
        .expect("should detect plugin requirement");
        assert_eq!(requirement.version_spec, "21");
        assert_eq!(requirement.resolved_major, Some(21));
    }

    #[test]
    fn resolves_chained_placeholders_and_rejects_cycles() {
        let mut properties = HashMap::new();
        properties.insert("java.version".to_string(), "17".to_string());
        properties.insert("target".to_string(), "${java.version}".to_string());
        assert_eq!(
            resolve_property_placeholders("${target}", &properties),
            Some("17".to_string())
        );

        let mut cyclic = HashMap::new();
        cyclic.insert("a".to_string(), "${b}".to_string());
        cyclic.insert("b".to_string(), "${a}".to_string());
        assert_eq!(resolve_property_placeholders("${a}", &cyclic), None);
    }
}
