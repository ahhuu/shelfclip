//! 剪贴板文本内容分类器（主类型识别 + 附加特征标签）
//!
//! 优先级：Color > Url > Log > Code > Text；同时检测任意文本中的内嵌 has_url / has_color。

use crate::db::models::ContentType;
use regex::Regex;
use std::sync::OnceLock;

/// 分类结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassificationResult {
    pub primary_type: ContentType,
    pub feature_tags: Vec<String>,
}

const CODE_EDITOR_APPS: &[&str] = &[
    "code.exe",
    "code - insiders.exe",
    "cursor.exe",
    "devenv.exe",
    "idea64.exe",
    "pycharm64.exe",
    "webstorm64.exe",
    "goland64.exe",
    "clion64.exe",
    "rustrover64.exe",
    "zed.exe",
    "sublime_text.exe",
    "windowsterminal.exe",
];

fn hex_color_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)#(?:[0-9a-f]{8}|[0-9a-f]{6}|[0-9a-f]{3})\b").unwrap_or_else(|_| unreachable!())
    })
}

fn func_color_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:rgba?|hsla?)\(\s*\d{1,3}(?:\.\d+)?%?\s*,\s*\d{1,3}(?:\.\d+)?%?\s*,\s*\d{1,3}(?:\.\d+)?%?(?:\s*,\s*(?:0|1|0?\.\d+))?\s*\)",
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:https?|ftp)://[^\s<>"']+"#).unwrap_or_else(|_| unreachable!())
    })
}

fn log_indicator_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:[a-z]*error\b|[a-z]*exception\b|\btraceback\b|\bfatal\b|\bpanic(?:ked)? at\b|\bcaused by\b|\bstack trace\b|\bstderr\b|^\s*at\s+[a-z0-9_.$<>]+\([^)]*\)|^\s*file\s+\x22.+\x22,\s*line\s+\d+|\[(?:err|error|warn|warning)\])",
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

/// 匹配常见结构化服务端日志行（时间戳 + TRACE/DEBUG/INFO/WARN/ERROR/FATAL 级别）
fn structured_log_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*(?:\[?\d{4}[-/]\d{2}[-/]\d{2}[T\s]\d{2}:\d{2}:\d{2}(?:[.,]\d+)?(?:Z|[+-]\d{2}:?\d{2})?\]?|\[?\d{2}:\d{2}:\d{2}(?:[.,]\d+)?\]?)\s+\[?(?:TRACE|DEBUG|INFO|WARN(?:ING)?|ERR(?:OR)?|FATAL|CRITICAL|PANIC)\]?\b",
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

fn code_keyword_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b(?:fn|let|mut|pub|struct|enum|impl|match|const|function|return|import|export|class|interface|type|async|await|def|elif|SELECT|INSERT|UPDATE|DELETE|FROM|WHERE|CREATE|TABLE)\b",
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

/// 校验函数色值各通道数值是否在合法范围内
fn is_valid_func_color(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let Some(open_idx) = lower.find('(') else {
        return false;
    };
    let Some(close_idx) = lower.rfind(')') else {
        return false;
    };
    let fn_name = &lower[..open_idx];
    let args: Vec<&str> = lower[open_idx + 1..close_idx]
        .split(',')
        .map(str::trim)
        .collect();

    match fn_name {
        "rgb" | "rgba" => {
            if (fn_name == "rgb" && args.len() != 3) || (fn_name == "rgba" && args.len() != 4) {
                return false;
            }
            for ch in &args[..3] {
                if let Ok(val) = ch.parse::<u16>() {
                    if val > 255 {
                        return false;
                    }
                } else {
                    return false;
                }
            }
            if args.len() == 4 {
                if let Ok(alpha) = args[3].parse::<f32>() {
                    if !(0.0..=1.0).contains(&alpha) {
                        return false;
                    }
                } else {
                    return false;
                }
            }
            true
        }
        "hsl" | "hsla" => {
            if (fn_name == "hsl" && args.len() != 3) || (fn_name == "hsla" && args.len() != 4) {
                return false;
            }
            let Ok(hue) = args[0].parse::<f32>() else {
                return false;
            };
            if !(0.0..=360.0).contains(&hue) {
                return false;
            }
            for pct in &args[1..3] {
                let Some(num) = pct.strip_suffix('%') else {
                    return false;
                };
                let Ok(val) = num.parse::<f32>() else {
                    return false;
                };
                if !(0.0..=100.0).contains(&val) {
                    return false;
                }
            }
            if args.len() == 4 {
                let Ok(alpha) = args[3].parse::<f32>() else {
                    return false;
                };
                if !(0.0..=1.0).contains(&alpha) {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

/// 判定整段文本是否为单一合法色值
fn is_standalone_color(trimmed: &str) -> bool {
    if trimmed.contains('\n') || trimmed.len() > 64 {
        return false;
    }
    if let Some(m) = hex_color_regex().find(trimmed) {
        if m.start() == 0 && m.end() == trimmed.len() {
            return true;
        }
    }
    if let Some(m) = func_color_regex().find(trimmed) {
        if m.start() == 0 && m.end() == trimmed.len() {
            return is_valid_func_color(trimmed);
        }
    }
    false
}

/// 判定整段文本是否为单一 URL
fn is_standalone_url(trimmed: &str) -> bool {
    if trimmed.contains('\n') || trimmed.contains(' ') || trimmed.contains('\t') {
        return false;
    }
    url_regex()
        .find(trimmed)
        .is_some_and(|m| m.start() == 0 && m.end() == trimmed.len())
}

/// 判定多行报错日志/堆栈或带时间戳的结构化服务日志
fn is_log_text(trimmed: &str) -> bool {
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() < 2 {
        return false;
    }
    let indicator_hits = lines
        .iter()
        .filter(|line| log_indicator_regex().is_match(line))
        .count();
    let structured_hits = lines
        .iter()
        .filter(|line| structured_log_line_regex().is_match(line))
        .count();
    indicator_hits >= 2
        || structured_hits >= 2
        || (indicator_hits >= 1 && structured_hits >= 1)
        || (indicator_hits >= 1
            && lines.iter().any(|line| {
                let l = line.trim_start();
                l.starts_with("at ") || l.starts_with("-->") || l.starts_with("File \"")
            }))
}

/// 代码启发式评分（IDE/终端来源加权）
fn is_code_text(trimmed: &str, source_app: Option<&str>) -> bool {
    let mut score = 0i32;
    let kw_hits = code_keyword_regex().find_iter(trimmed).count();
    if kw_hits >= 2 {
        score += 3;
    } else if kw_hits == 1 {
        score += 1;
    }

    let punct_hits = trimmed
        .chars()
        .filter(|ch| matches!(ch, '{' | '}' | ';' | '=' | '<' | '>' | '[' | ']'))
        .count();
    if punct_hits >= 4 {
        score += 2;
    } else if punct_hits >= 2 && trimmed.contains("=>") {
        score += 2;
    }

    let indented_lines = trimmed
        .lines()
        .filter(|line| line.starts_with("  ") || line.starts_with('\t'))
        .count();
    if indented_lines >= 2 {
        score += 2;
    }

    if source_app.is_some_and(|app| {
        CODE_EDITOR_APPS
            .iter()
            .any(|editor| app.eq_ignore_ascii_case(editor))
    }) {
        score += 1;
    }

    score >= 3
}

/// 对文本进行主类型识别与附加特征标签提取
pub fn classify_text(text: &str, source_app: Option<&str>) -> ClassificationResult {
    let trimmed = text.trim();
    let mut feature_tags = Vec::new();

    if url_regex().is_match(trimmed) {
        feature_tags.push("has_url".to_string());
    }
    let has_hex_color = hex_color_regex().is_match(trimmed);
    let has_func_color = func_color_regex()
        .find_iter(trimmed)
        .any(|m| is_valid_func_color(m.as_str()));
    if has_hex_color || has_func_color {
        feature_tags.push("has_color".to_string());
    }

    let primary_type = if is_standalone_color(trimmed) {
        ContentType::Color
    } else if is_standalone_url(trimmed) {
        ContentType::Url
    } else if is_log_text(trimmed) {
        ContentType::Log
    } else if is_code_text(trimmed, source_app) {
        ContentType::Code
    } else {
        ContentType::Text
    };

    ClassificationResult {
        primary_type,
        feature_tags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_color_classification_and_bounds() {
        for valid in [
            "#fff",
            "#3B82F6",
            "#3b82f680",
            "rgb(245, 165, 36)",
            "rgba(20, 20, 24, 0.55)",
            "hsl(210, 80%, 50%)",
            "hsla(120, 100%, 40%, 0.8)",
        ] {
            assert_eq!(
                classify_text(valid, None).primary_type,
                ContentType::Color,
                "应识别为 color: {valid}"
            );
        }
        // 超范围 RGB 值不得误识别为 color
        assert_eq!(
            classify_text("rgb(999, 0, 0)", None).primary_type,
            ContentType::Text
        );
    }

    #[test]
    fn test_url_and_embedded_features() {
        let res = classify_text("https://example.com/docs?utm_source=test", None);
        assert_eq!(res.primary_type, ContentType::Url);
        assert!(res.feature_tags.contains(&"has_url".to_string()));

        let mixed = classify_text("主色是 #F5A524，文档见 https://example.com", None);
        assert_eq!(mixed.primary_type, ContentType::Text);
        assert!(mixed.feature_tags.contains(&"has_url".to_string()));
        assert!(mixed.feature_tags.contains(&"has_color".to_string()));
    }

    #[test]
    fn test_log_classification_multilang() {
        let js_err = "TypeError: Cannot read properties of undefined\n    at render (app.js:12:4)";
        assert_eq!(classify_text(js_err, None).primary_type, ContentType::Log);

        let py_err = "Traceback (most recent call last):\n  File \"main.py\", line 10, in <module>\nValueError: bad input";
        assert_eq!(classify_text(py_err, None).primary_type, ContentType::Log);

        let rust_err = "thread 'main' panicked at src/main.rs:12:5\nerror: exit code 101";
        assert_eq!(classify_text(rust_err, None).primary_type, ContentType::Log);

        // 带时间戳 INFO/WARN/ERROR 结构化服务端日志（单行 ERROR 也必须识别为 Log）
        let server_log = concat!(
            "2026-12-31 11:00:01 INFO boot server start\n",
            "2026-12-31 11:00:02 INFO loading config.toml\n",
            "2026-12-31 11:00:03 WARN cache miss for key=user_42\n",
            "2026-12-31 11:00:04 ERROR failed to connect db: timeout after 3000ms\n",
            "2026-12-31 11:00:05 INFO retrying connection 1/3"
        );
        assert_eq!(
            classify_text(server_log, None).primary_type,
            ContentType::Log
        );

        // 普通多行中文备忘不应误判为日志
        assert_eq!(
            classify_text("第一行备忘\n第二行记得开会", None).primary_type,
            ContentType::Text
        );
    }

    #[test]
    fn test_code_classification_with_source_boost() {
        let snippet = "pub fn add(left: i32, right: i32) -> i32 {\n    return left + right;\n}";
        assert_eq!(classify_text(snippet, Some("Code.exe")).primary_type, ContentType::Code);
        assert_eq!(
            classify_text("今天天气不错，适合散步。", Some("notepad.exe")).primary_type,
            ContentType::Text
        );
    }
}
