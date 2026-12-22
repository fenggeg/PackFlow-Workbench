use crate::models::build::BuildCommandPayload;
use crate::models::environment::EnvironmentSource;

pub fn build_command_preview(payload: BuildCommandPayload) -> String {
    let options = payload.options;
    let environment = payload.environment;
    let executable = if environment.use_maven_wrapper && environment.has_maven_wrapper {
        "mvnw.cmd".to_string()
    } else {
        environment
            .maven_path
            .or(environment.maven_home)
            .map(quote_if_needed)
            .unwrap_or_else(|| "mvn.cmd".to_string())
    };

    let mut args = Vec::new();
    args.push(executable);

    if options.goals.is_empty() {
        args.push("package".to_string());
    } else {
        args.extend(options.goals);
    }

    if !options.selected_module_path.trim().is_empty() {
        args.push("-pl".to_string());
        args.push(quote_if_needed(options.selected_module_path));
    }

    if options.also_make {
        args.push("-am".to_string());
    }
    if options.skip_tests {
        args.push("-Dmaven.test.skip=true".to_string());
    }
    if matches!(environment.settings_xml_source, EnvironmentSource::Manual) {
        if let Some(settings_xml_path) = environment.settings_xml_path {
            args.push("-s".to_string());
            args.push(quote_if_needed(settings_xml_path));
        }
    }
    if matches!(environment.local_repo_source, EnvironmentSource::Manual) {
        if let Some(local_repo_path) = environment.local_repo_path {
            // 整条参数一起加引号：只包路径会让 `-Dmaven.repo.local="C:\Program Files\..."` 在空格处被拆开
            args.push(quote_if_needed(format!(
                "-Dmaven.repo.local={}",
                local_repo_path
            )));
        }
    }
    if !options.profiles.is_empty() {
        args.push(format!("-P{}", quote_if_needed(options.profiles.join(","))));
    }
    for (key, value) in options.properties {
        let raw = if let Some(bool_value) = value.as_bool() {
            format!("-D{}={}", key, bool_value)
        } else if let Some(string_value) = value.as_str() {
            format!("-D{}={}", key, string_value)
        } else {
            format!("-D{}={}", key, value)
        };
        // 整体按需要加引号，避免 key/value 中的空格与 cmd 元字符被解释
        args.push(quote_if_needed(raw));
    }
    args.extend(options.custom_args);

    args.join(" ")
}

fn quote_if_needed(value: String) -> String {
    if value.is_empty()
        || value
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '"' | '&' | '|' | '<' | '>' | '^' | '%' | '(' | ')'))
    {
        // Windows cmd 双引号内：内嵌 " 转义为 ""（经命令行程序解析后还原为单个 "）
        let escaped_quotes = value.replace('"', "\"\"");
        // cmd.exe 会在解析引号前展开 %VAR%（引号挡不住）。把 % 拆成 " % " 的分段
        // 引号拼接（相邻引号段在参数解析时仍属于同一个参数），让它保留为字面字符
        let escaped = escaped_quotes.replace('%', "\"%\"");
        format!("\"{}\"", escaped)
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::quote_if_needed;
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    #[test]
    fn leaves_plain_values_unquoted() {
        assert_eq!(quote_if_needed("abc".to_string()), "abc");
        assert_eq!(quote_if_needed("clean".to_string()), "clean");
    }

    #[test]
    fn quotes_values_with_spaces_or_metacharacters() {
        assert_eq!(quote_if_needed("a b".to_string()), "\"a b\"");
        assert_eq!(quote_if_needed("a&b".to_string()), "\"a&b\"");
        assert_eq!(quote_if_needed("(x)".to_string()), "\"(x)\"");
    }

    #[test]
    fn doubles_embedded_quotes() {
        assert_eq!(quote_if_needed("a\"b".to_string()), "\"a\"\"b\"");
    }

    #[test]
    fn splits_percent_to_prevent_env_expansion() {
        assert_eq!(
            quote_if_needed("a%PATH%b".to_string()),
            "\"a\"%\"PATH\"%\"b\""
        );
        assert_eq!(quote_if_needed("50%".to_string()), "\"50\"%\"\"");
    }

    #[test]
    fn quoted_value_reaches_batch_process_literally() {
        let dir = std::env::temp_dir().join(format!("pf-quote-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let probe = dir.join("probe.cmd");
        fs::write(&probe, "@echo off\r\necho ARG=[%1]\r\n").expect("write probe");
        let probe_str = probe.to_string_lossy().to_string();

        for raw in ["a b", "a%PF_TEST_VAR%b", "a&b", "a\"b"] {
            let quoted = quote_if_needed(raw.to_string());
            let line = format!("\"{}\" {}", probe_str, quoted);
            let output = Command::new("cmd.exe")
                .env("PF_TEST_VAR", "EXPANDED")
                .raw_arg(format!("/S /C \"{}\"", line))
                .output()
                .expect("run cmd");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "cmd failed: {}", stdout);
            assert!(
                !stdout.contains("EXPANDED"),
                "environment variable must not expand for {:?}: {}",
                raw,
                stdout
            );
            if raw == "a%PF_TEST_VAR%b" {
                assert!(stdout.contains("PF_TEST_VAR"), "literal percent lost: {}", stdout);
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
