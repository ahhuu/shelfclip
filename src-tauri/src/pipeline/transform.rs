//! 格式转换管线（对齐规格书 §4.7）：纯函数实现，零副作用、全覆盖单元测试

use crate::error::AppError;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use url::Url;

/// 支持的格式转换动作
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransformAction {
    // 文本清洗
    StripFormatting,
    CleanInvisibleChars,
    CollapseBlankLines,
    TrimWhitespace,
    NormalizePunctuation,
    // 代码与日志
    Dedent,
    WrapCodeBlock,
    ExtractErrorLines,
    // URL 处理
    StripUrlTracking,
    UrlToMarkdown,
    // 颜色转换
    ColorToHex,
    ColorToRgb,
    ColorToHsl,
    // 多选合并
    MergeNewlines,
    MergeNumbered,
    MergeBulleted,
    MergeBlockquote,
    MergeJsonArray,
    MergeCsvColumn,
    // 安全脱敏
    RedactSafe,
}

impl TransformAction {
    /// 判断是否为多选合并类动作
    pub fn is_merge(self) -> bool {
        matches!(
            self,
            Self::MergeNewlines
                | Self::MergeNumbered
                | Self::MergeBulleted
                | Self::MergeBlockquote
                | Self::MergeJsonArray
                | Self::MergeCsvColumn
        )
    }
}

/// 转换输出去向
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransformOutputMode {
    Paste,
    CopyOnly,
    SaveAsNew,
}

/// 可选转换参数（如手动指定代码块语言、报错提取上下文行数）
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TransformOptions {
    pub language: Option<String>,
    pub context_lines: Option<usize>,
}

/// 另存为目标文件格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveFileFormat {
    Txt,
    Md,
    Json,
    Png,
    Jpg,
}

/// 统一换行符为 `\n`
fn normalize_line_endings(input: &str) -> String {
    input.replace("\r\n", "\n").replace('\r', "\n")
}

/// 替换 NBSP 为普通空格并移除常见零宽字符与 BOM
pub fn clean_invisible_chars(input: &str) -> String {
    let mut cleaned = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\u{00A0}' => cleaned.push(' '),
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' => {}
            other => cleaned.push(other),
        }
    }
    cleaned
}

/// 合并连续 2 个及以上的空行（含仅空白行）为单个空行
pub fn collapse_blank_lines(input: &str) -> String {
    let normalized = normalize_line_endings(input);
    let mut output_lines: Vec<&str> = Vec::new();
    let mut prev_blank = false;

    for line in normalized.split('\n') {
        let is_blank = line.trim().is_empty();
        if is_blank {
            if !prev_blank {
                output_lines.push("");
                prev_blank = true;
            }
        } else {
            output_lines.push(line);
            prev_blank = false;
        }
    }
    output_lines.join("\n")
}

/// 修剪整体首尾空白，并去除每行末尾的多余水平空白
pub fn trim_whitespace(input: &str) -> String {
    let normalized = normalize_line_endings(input);
    normalized
        .trim()
        .split('\n')
        .map(|line| line.trim_end_matches(|c| c == ' ' || c == '\t'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 全角标点与全角空格转为半角等效字符
pub fn normalize_punctuation(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            '，' => ',',
            '。' => '.',
            '！' => '!',
            '？' => '?',
            '；' => ';',
            '：' => ':',
            '（' => '(',
            '）' => ')',
            '【' => '[',
            '】' => ']',
            '“' | '”' => '"',
            '‘' | '’' => '\'',
            '、' => ',',
            '\u{3000}' => ' ',
            other => other,
        };
        out.push(mapped);
    }
    out
}

/// 计算单行前导空白的视觉宽度（`\t` 计为 4 列）
fn leading_indent_width(line: &str) -> usize {
    let mut width = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => width += 1,
            '\t' => width += 4,
            _ => break,
        }
    }
    width
}

/// 按视觉宽度去除单行前导缩进
fn strip_leading_indent(line: &str, target_width: usize) -> &str {
    let mut removed = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        if removed >= target_width {
            return &line[byte_idx..];
        }
        match ch {
            ' ' => removed += 1,
            '\t' => removed += 4,
            _ => return &line[byte_idx..],
        }
    }
    ""
}

/// 去除所有非空行的公共前导缩进（保留相对缩进层次）
pub fn dedent_code(input: &str) -> String {
    let normalized = normalize_line_endings(input);
    let min_indent = normalized
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .map(leading_indent_width)
        .min()
        .unwrap_or(0);

    if min_indent == 0 {
        return normalized;
    }

    normalized
        .split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                ""
            } else {
                strip_leading_indent(line, min_indent)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 根据内容特征与来源编辑器启发式猜测 Markdown 代码块语言标签
pub fn guess_code_language(code: &str, source_app: Option<&str>) -> &'static str {
    let trimmed = code.trim();
    let app_lower = source_app.unwrap_or("").to_ascii_lowercase();

    // 高置信度内容结构判断
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
            return "json";
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<!doctype html") || lower.contains("<html") || lower.contains("</div>") {
        return "html";
    }
    if (lower.starts_with("select ")
        || lower.starts_with("insert ")
        || lower.starts_with("update ")
        || lower.starts_with("delete ")
        || lower.starts_with("create table"))
        && (lower.contains(" from ") || lower.contains(" into ") || lower.contains(" where "))
    {
        return "sql";
    }
    if trimmed.contains("fn ") && (trimmed.contains("let mut ") || trimmed.contains("-> ") || trimmed.contains("impl ")) {
        return "rust";
    }
    if (trimmed.contains("interface ") || trimmed.contains(": string") || trimmed.contains(": number"))
        && (trimmed.contains("const ") || trimmed.contains("export ") || trimmed.contains("function "))
    {
        return "typescript";
    }
    if trimmed.contains("const ") || trimmed.contains("=>") || trimmed.contains("console.log(") {
        return "javascript";
    }
    if (trimmed.contains("def ") && trimmed.contains(':'))
        || trimmed.contains("import ") && trimmed.contains("from ") && !trimmed.contains(';')
        || trimmed.contains("elif ")
    {
        return "python";
    }
    if trimmed.contains("package ") && trimmed.contains("func ") {
        return "go";
    }
    if trimmed.contains("public class ") || trimmed.contains("System.out.println") {
        return "java";
    }
    if trimmed.contains("namespace ") && trimmed.contains("Console.WriteLine") {
        return "csharp";
    }
    if trimmed.contains("#include ") || trimmed.contains("std::") {
        return "cpp";
    }
    if trimmed.contains("Get-") || trimmed.contains("Set-") || trimmed.contains("$env:") {
        return "powershell";
    }
    if trimmed.starts_with("#!/bin/") || trimmed.contains("sudo ") || trimmed.contains("apt-get ") {
        return "bash";
    }
    if trimmed.contains('{') && trimmed.contains(':') && trimmed.contains(';') && trimmed.contains('.') {
        return "css";
    }

    // 内容无法确定时结合来源 IDE 做辅助加权
    if app_lower.contains("pycharm") {
        "python"
    } else if app_lower.contains("rustrover") {
        "rust"
    } else if app_lower.contains("goland") {
        "go"
    } else if app_lower.contains("idea") {
        "java"
    } else if app_lower.contains("powershell") {
        "powershell"
    } else {
        ""
    }
}

/// 将代码包裹为 Markdown 代码块（正文已含 ``` 时自动切换 ~~~~ 围栏避免嵌套破坏）
pub fn wrap_markdown_code_block(
    code: &str,
    explicit_language: Option<&str>,
    source_app: Option<&str>,
) -> String {
    let normalized = normalize_line_endings(code);
    let trimmed_body = normalized.trim_end_matches('\n');
    let lang = match explicit_language.map(str::trim) {
        Some(custom) if !custom.is_empty() && custom != "auto" => custom,
        _ => guess_code_language(trimmed_body, source_app),
    };
    let fence = if trimmed_body.contains("```") {
        "~~~~"
    } else {
        "```"
    };
    format!("{fence}{lang}\n{trimmed_body}\n{fence}")
}

fn error_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:[a-z]*error\b|[a-z]*exception\b|\btraceback\b|\bfatal\b|\bpanic(?:ked)? at\b|\bcaused by\b)")
            .unwrap_or_else(|_| unreachable!())
    })
}

/// 提取包含错误/异常特征的行及其前后 context_lines 行（重叠区间自动合并，断开处用 --- 分隔）
pub fn extract_error_lines(log: &str, context_lines: usize) -> Result<String, AppError> {
    let normalized = normalize_line_endings(log);
    let lines: Vec<&str> = normalized.split('\n').collect();
    let re = error_line_regex();

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if re.is_match(line) {
            let start = idx.saturating_sub(context_lines);
            let end = (idx + context_lines).min(lines.len().saturating_sub(1));
            if let Some(last) = ranges.last_mut() {
                if start <= last.1 + 1 {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            ranges.push((start, end));
        }
    }

    if ranges.is_empty() {
        return Err(AppError::InvalidArgument(
            "未检测到报错或异常关键词行".to_string(),
        ));
    }

    let chunks: Vec<String> = ranges
        .into_iter()
        .map(|(start, end)| lines[start..=end].join("\n"))
        .collect();
    Ok(chunks.join("\n---\n"))
}

fn inline_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // 仅匹配 RFC 3986 允许的 ASCII URL 字符，避免把紧邻的中文标点/正文吞入查询参数
        Regex::new(r"(?i)(?:https?|ftp)://[A-Za-z0-9\-._~:/?#\[\]@!$&'()*+,;=%]+")
            .unwrap_or_else(|_| unreachable!())
    })
}

/// 检查查询参数名是否命中跟踪参数规则（忽略大小写，支持前缀通配如 utm_*）
fn matches_tracking_pattern(param_name: &str, patterns: &[String]) -> bool {
    let lower_name = param_name.to_ascii_lowercase();
    patterns.iter().any(|raw| {
        let pat = raw.trim().to_ascii_lowercase();
        if pat.is_empty() {
            return false;
        }
        if let Some(prefix) = pat.strip_suffix('*') {
            lower_name.starts_with(prefix)
        } else {
            lower_name == pat
        }
    })
}

/// 剥离单个 URL 中的跟踪查询参数，保留其余参数与锚点
fn strip_single_url(raw_url: &str, patterns: &[String]) -> String {
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| !matches_tracking_pattern(key, patterns))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        let mut pairs = parsed.query_pairs_mut();
        pairs.clear();
        pairs.extend_pairs(kept.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    parsed.to_string()
}

/// 分离正则匹配到的 URL 末尾不属于链接本身的外围标点（如句末的 `.,;:!?)]}`）
fn split_trailing_url_punctuation(matched: &str) -> (&str, &str) {
    let mut end = matched.len();
    for (idx, ch) in matched.char_indices().rev() {
        let should_trim = match ch {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                let prefix = &matched[..idx];
                prefix.matches('(').count() <= prefix.matches(')').count()
            }
            ']' => {
                let prefix = &matched[..idx];
                prefix.matches('[').count() <= prefix.matches(']').count()
            }
            '}' => {
                let prefix = &matched[..idx];
                prefix.matches('{').count() <= prefix.matches('}').count()
            }
            _ => false,
        };
        if should_trim {
            end = idx;
        } else {
            break;
        }
    }
    (&matched[..end], &matched[end..])
}

/// 剥离文本中所有 URL（或独立 URL）上的跟踪参数
pub fn strip_url_tracking_params(input: &str, patterns: &[String]) -> String {
    if patterns.is_empty() {
        return input.to_string();
    }
    let re = inline_url_regex();
    let mut result = String::with_capacity(input.len());
    let mut last_end = 0usize;

    for matched in re.find_iter(input) {
        result.push_str(&input[last_end..matched.start()]);
        let (clean_candidate, trailing_punct) = split_trailing_url_punctuation(matched.as_str());
        result.push_str(&strip_single_url(clean_candidate, patterns));
        result.push_str(trailing_punct);
        last_end = matched.end();
    }
    result.push_str(&input[last_end..]);
    result
}

fn html_anchor_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<a\b[^>]*>([\s\S]*?)</a>").unwrap_or_else(|_| unreachable!())
    })
}

fn html_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap_or_else(|_| unreachable!()))
}

/// 解码常见 HTML 字符实体
fn decode_basic_html_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

/// 从 HTML 载荷中提取 `<a>` 标签内的纯文本标题
fn extract_anchor_title_from_html(html: &str) -> Option<String> {
    let caps = html_anchor_regex().captures(html)?;
    let inner = caps.get(1)?.as_str();
    let stripped = html_tag_regex().replace_all(inner, "");
    let decoded = decode_basic_html_entities(&stripped);
    let collapsed = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

/// 将 URL 转为 Markdown 链接（标题优先取 HTML 锚文本，否则回退域名）
pub fn url_to_markdown_link(raw_text: &str, html_payload: Option<&str>) -> Result<String, AppError> {
    let trimmed = raw_text.trim();
    let candidate = inline_url_regex()
        .find(trimmed)
        .map(|m| split_trailing_url_punctuation(m.as_str()).0)
        .unwrap_or(trimmed);

    let parsed = Url::parse(candidate)
        .map_err(|_| AppError::InvalidArgument("未检测到合法的 URL".to_string()))?;

    let raw_title = html_payload
        .and_then(extract_anchor_title_from_html)
        .or_else(|| parsed.host_str().map(str::to_string))
        .unwrap_or_else(|| parsed.to_string());

    // 转义方括号避免破坏 Markdown 链接语法
    let safe_title = raw_title.replace('[', "\\[").replace(']', "\\]");
    Ok(format!("[{safe_title}]({parsed})"))
}

/// 标准化 RGBA 颜色值（各通道 0.0..=1.0）
#[derive(Debug, Clone, Copy)]
struct RgbaColor {
    red: f64,
    green: f64,
    blue: f64,
    alpha: Option<f64>,
}

fn format_alpha(alpha: f64) -> String {
    let rounded = (alpha.clamp(0.0, 1.0) * 100.0).round() / 100.0;
    let raw = format!("{rounded:.2}");
    let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn hsl_to_rgb(hue_deg: f64, sat: f64, light: f64) -> (f64, f64, f64) {
    let h = hue_deg.rem_euclid(360.0) / 60.0;
    let chroma = (1.0 - (2.0 * light - 1.0).abs()) * sat;
    let second = chroma * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = if h < 1.0 {
        (chroma, second, 0.0)
    } else if h < 2.0 {
        (second, chroma, 0.0)
    } else if h < 3.0 {
        (0.0, chroma, second)
    } else if h < 4.0 {
        (0.0, second, chroma)
    } else if h < 5.0 {
        (second, 0.0, chroma)
    } else {
        (chroma, 0.0, second)
    };
    let offset = light - chroma / 2.0;
    (
        (r1 + offset).clamp(0.0, 1.0),
        (g1 + offset).clamp(0.0, 1.0),
        (b1 + offset).clamp(0.0, 1.0),
    )
}

fn rgb_to_hsl(red: f64, green: f64, blue: f64) -> (f64, f64, f64) {
    let max_c = red.max(green).max(blue);
    let min_c = red.min(green).min(blue);
    let delta = max_c - min_c;
    let light = (max_c + min_c) / 2.0;

    if delta < 1e-6 {
        return (0.0, 0.0, light);
    }

    let sat = delta / (1.0 - (2.0 * light - 1.0).abs());
    let hue = if (max_c - red).abs() < 1e-6 {
        60.0 * ((green - blue) / delta).rem_euclid(6.0)
    } else if (max_c - green).abs() < 1e-6 {
        60.0 * ((blue - red) / delta + 2.0)
    } else {
        60.0 * ((red - green) / delta + 4.0)
    };
    (hue.rem_euclid(360.0), sat.clamp(0.0, 1.0), light.clamp(0.0, 1.0))
}

fn color_extract_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:#(?:[0-9a-f]{8}|[0-9a-f]{6}|[0-9a-f]{3})\b|(?:rgba?|hsla?)\(\s*[^)]+\))",
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

/// 解析 HEX / RGB / RGBA / HSL / HSLA 颜色字符串
fn parse_color(raw: &str) -> Result<RgbaColor, AppError> {
    let candidate = color_extract_regex()
        .find(raw.trim())
        .map(|m| m.as_str())
        .ok_or_else(|| AppError::InvalidArgument("未检测到有效的色值".to_string()))?;

    if let Some(hex) = candidate.strip_prefix('#') {
        let expanded = match hex.len() {
            3 => hex
                .chars()
                .flat_map(|c| [c, c])
                .collect::<String>(),
            6 | 8 => hex.to_string(),
            _ => return Err(AppError::InvalidArgument("不支持的 HEX 色值长度".to_string())),
        };
        let r = u8::from_str_radix(&expanded[0..2], 16)
            .map_err(|_| AppError::InvalidArgument("HEX 红色通道无效".to_string()))?;
        let g = u8::from_str_radix(&expanded[2..4], 16)
            .map_err(|_| AppError::InvalidArgument("HEX 绿色通道无效".to_string()))?;
        let b = u8::from_str_radix(&expanded[4..6], 16)
            .map_err(|_| AppError::InvalidArgument("HEX 蓝色通道无效".to_string()))?;
        let alpha = if expanded.len() == 8 {
            let a = u8::from_str_radix(&expanded[6..8], 16)
                .map_err(|_| AppError::InvalidArgument("HEX 透明度通道无效".to_string()))?;
            Some((a as f64) / 255.0)
        } else {
            None
        };
        return Ok(RgbaColor {
            red: (r as f64) / 255.0,
            green: (g as f64) / 255.0,
            blue: (b as f64) / 255.0,
            alpha,
        });
    }

    let lower = candidate.to_ascii_lowercase();
    let open = lower
        .find('(')
        .ok_or_else(|| AppError::InvalidArgument("色值格式缺少括号".to_string()))?;
    let close = lower
        .rfind(')')
        .ok_or_else(|| AppError::InvalidArgument("色值格式括号未闭合".to_string()))?;
    let fn_name = &lower[..open];
    let args: Vec<&str> = lower[open + 1..close]
        .split(',')
        .map(str::trim)
        .collect();

    let parse_alpha = |raw_a: &str| -> Result<f64, AppError> {
        let val = raw_a
            .parse::<f64>()
            .map_err(|_| AppError::InvalidArgument("色值透明度通道无效".to_string()))?;
        if !(0.0..=1.0).contains(&val) {
            return Err(AppError::InvalidArgument("透明度必须在 0 到 1 之间".to_string()));
        }
        Ok(val)
    };

    match fn_name {
        "rgb" | "rgba" => {
            let expected = if fn_name == "rgb" { 3 } else { 4 };
            if args.len() != expected {
                return Err(AppError::InvalidArgument("RGB 参数数量不正确".to_string()));
            }
            let parse_rgb_channel = |ch: &str| -> Result<f64, AppError> {
                let v = ch
                    .parse::<f64>()
                    .map_err(|_| AppError::InvalidArgument("RGB 通道数值无效".to_string()))?;
                if !(0.0..=255.0).contains(&v) {
                    return Err(AppError::InvalidArgument("RGB 通道必须在 0 到 255 之间".to_string()));
                }
                Ok(v / 255.0)
            };
            let alpha = if expected == 4 {
                Some(parse_alpha(args[3])?)
            } else {
                None
            };
            Ok(RgbaColor {
                red: parse_rgb_channel(args[0])?,
                green: parse_rgb_channel(args[1])?,
                blue: parse_rgb_channel(args[2])?,
                alpha,
            })
        }
        "hsl" | "hsla" => {
            let expected = if fn_name == "hsl" { 3 } else { 4 };
            if args.len() != expected {
                return Err(AppError::InvalidArgument("HSL 参数数量不正确".to_string()));
            }
            let hue = args[0]
                .parse::<f64>()
                .map_err(|_| AppError::InvalidArgument("HSL 色相值无效".to_string()))?;
            let parse_pct = |raw_pct: &str| -> Result<f64, AppError> {
                let num = raw_pct
                    .strip_suffix('%')
                    .ok_or_else(|| AppError::InvalidArgument("HSL 饱和度/亮度必须带 %".to_string()))?
                    .parse::<f64>()
                    .map_err(|_| AppError::InvalidArgument("HSL 百分比数值无效".to_string()))?;
                if !(0.0..=100.0).contains(&num) {
                    return Err(AppError::InvalidArgument("HSL 百分比必须在 0% 到 100% 之间".to_string()));
                }
                Ok(num / 100.0)
            };
            let sat = parse_pct(args[1])?;
            let light = parse_pct(args[2])?;
            let (red, green, blue) = hsl_to_rgb(hue, sat, light);
            let alpha = if expected == 4 {
                Some(parse_alpha(args[3])?)
            } else {
                None
            };
            Ok(RgbaColor {
                red,
                green,
                blue,
                alpha,
            })
        }
        _ => Err(AppError::InvalidArgument("不支持的色值函数".to_string())),
    }
}

/// 将色值转换为 HEX / RGB / HSL 目标格式
pub fn convert_color(raw: &str, target: TransformAction) -> Result<String, AppError> {
    let color = parse_color(raw)?;
    let r = (color.red * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = (color.green * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = (color.blue * 255.0).round().clamp(0.0, 255.0) as u8;

    match target {
        TransformAction::ColorToHex => {
            if let Some(a) = color.alpha {
                if a < 1.0 - 1e-4 {
                    let a_byte = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                    return Ok(format!("#{r:02X}{g:02X}{b:02X}{a_byte:02X}"));
                }
            }
            Ok(format!("#{r:02X}{g:02X}{b:02X}"))
        }
        TransformAction::ColorToRgb => {
            if let Some(a) = color.alpha {
                if a < 1.0 - 1e-4 {
                    return Ok(format!("rgba({r}, {g}, {b}, {})", format_alpha(a)));
                }
            }
            Ok(format!("rgb({r}, {g}, {b})"))
        }
        TransformAction::ColorToHsl => {
            let (h, s, l) = rgb_to_hsl(color.red, color.green, color.blue);
            let h_int = h.round() as i32;
            let s_int = (s * 100.0).round() as i32;
            let l_int = (l * 100.0).round() as i32;
            if let Some(a) = color.alpha {
                if a < 1.0 - 1e-4 {
                    return Ok(format!(
                        "hsla({h_int}, {s_int}%, {l_int}%, {})",
                        format_alpha(a)
                    ));
                }
            }
            Ok(format!("hsl({h_int}, {s_int}%, {l_int}%)"))
        }
        _ => Err(AppError::InvalidArgument("非颜色转换动作".to_string())),
    }
}

/// 按 RFC 4180 规则转义单个 CSV 字段
fn escape_csv_field(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// 将多条文本按指定格式合并
pub fn merge_texts(items: &[String], action: TransformAction) -> Result<String, AppError> {
    match action {
        TransformAction::MergeNewlines => Ok(items.join("\n")),
        TransformAction::MergeNumbered => Ok(items
            .iter()
            .enumerate()
            .map(|(idx, text)| format!("{}. {text}", idx + 1))
            .collect::<Vec<_>>()
            .join("\n")),
        TransformAction::MergeBulleted => Ok(items
            .iter()
            .map(|text| format!("- {text}"))
            .collect::<Vec<_>>()
            .join("\n")),
        TransformAction::MergeBlockquote => Ok(items
            .iter()
            .map(|text| {
                normalize_line_endings(text)
                    .split('\n')
                    .map(|line| format!("> {line}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n>\n")),
        TransformAction::MergeJsonArray => serde_json::to_string_pretty(items)
            .map_err(|err| AppError::InvalidArgument(format!("序列化 JSON 数组失败: {err}"))),
        TransformAction::MergeCsvColumn => Ok(items
            .iter()
            .map(|text| escape_csv_field(text))
            .collect::<Vec<_>>()
            .join("\n")),
        _ => Err(AppError::InvalidArgument("非多选合并动作".to_string())),
    }
}

/// 组装另存为文本类文件（.txt / .md / .json）的 UTF-8 内容
pub fn prepare_save_text_content(
    items: &[String],
    format: SaveFileFormat,
) -> Result<String, AppError> {
    match format {
        SaveFileFormat::Txt | SaveFileFormat::Md => Ok(items.join("\n\n")),
        SaveFileFormat::Json => {
            if items.len() == 1 {
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&items[0]) {
                    return serde_json::to_string_pretty(&parsed)
                        .map_err(|err| AppError::InvalidArgument(format!("格式化 JSON 失败: {err}")));
                }
            }
            serde_json::to_string_pretty(items)
                .map_err(|err| AppError::InvalidArgument(format!("序列化 JSON 数组失败: {err}")))
        }
        SaveFileFormat::Png | SaveFileFormat::Jpg => {
            Err(AppError::InvalidArgument("图片格式不适用于文本导出".to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_text_cleanup_transforms() {
        assert_eq!(clean_invisible_chars("a\u{00A0}b\u{200B}c\u{FEFF}"), "a bc");
        assert_eq!(
            collapse_blank_lines("line1\r\n\r\n   \r\n\r\nline2\n\nline3"),
            "line1\n\nline2\n\nline3"
        );
        assert_eq!(
            trim_whitespace("  \n  hello   \n\tworld\t \n  "),
            "hello\n\tworld"
        );
        assert_eq!(
            normalize_punctuation("你好，世界！（测试）：【ok】“a”‘b’、\u{3000}end。"),
            "你好,世界!(测试):[ok]\"a\"'b', end."
        );
    }

    #[test]
    fn test_dedent_and_code_block_wrap() {
        let indented = "    fn main() {\n        println!(\"hi\");\n    }\n";
        let dedented = dedent_code(indented);
        assert_eq!(dedented, "fn main() {\n    println!(\"hi\");\n}\n");

        assert_eq!(
            guess_code_language("fn run() -> i32 { let mut x = 1; x }", None),
            "rust"
        );
        assert_eq!(guess_code_language("x = 1", Some("pycharm64.exe")), "python");

        let wrapped = wrap_markdown_code_block(indented.trim_end(), Some("rust"), None);
        assert!(wrapped.starts_with("```rust\n"));
        assert!(wrapped.ends_with("\n```"));

        // 内含 ``` 时自动切换 ~~~~ 围栏避免破坏 Markdown 渲染
        let nested = "const doc = \"```js\\n```\";";
        let wrapped_nested = wrap_markdown_code_block(nested, Some("js"), None);
        assert!(wrapped_nested.starts_with("~~~~js\n"));
        assert!(wrapped_nested.ends_with("\n~~~~"));
    }

    #[test]
    fn test_extract_error_lines_overlap_and_disjoint() {
        let log = [
            "info 0",
            "info 1",
            "info 2",
            "Error: boom 1",
            "info 4",
            "info 5",
            "info 6",
            "info 7",
            "info 8",
            "Exception: boom 2",
            "info 10",
        ]
        .join("\n");
        let extracted = extract_error_lines(&log, 1).expect("应命中报错");
        assert!(extracted.contains("info 2\nError: boom 1\ninfo 4"));
        assert!(extracted.contains("\n---\n"));
        assert!(extracted.contains("info 8\nException: boom 2\ninfo 10"));

        let no_err = extract_error_lines("all good\nstill fine", 3);
        assert!(no_err.is_err());
    }

    #[test]
    fn test_url_tracking_strip_and_markdown_link() {
        let patterns = vec![
            "utm_*".to_string(),
            "spm".to_string(),
            "fbclid".to_string(),
        ];
        let raw_url = "https://example.com/post?id=42&utm_source=x&utm_medium=y&spm=a1&fbclid=zz#top";
        assert_eq!(
            strip_url_tracking_params(raw_url, &patterns),
            "https://example.com/post?id=42#top"
        );
        let embedded = "文档链接 https://example.com/?utm_source=app。请查看";
        assert_eq!(
            strip_url_tracking_params(embedded, &patterns),
            "文档链接 https://example.com/。请查看"
        );

        let html = r#"<a href="https://example.com/doc">Rust <b>文档</b> [v2]</a>"#;
        assert_eq!(
            url_to_markdown_link("https://example.com/doc", Some(html)).expect("转 md"),
            "[Rust 文档 \\[v2\\]](https://example.com/doc)"
        );
        assert_eq!(
            url_to_markdown_link("https://example.com/doc", None).expect("回退域名"),
            "[example.com](https://example.com/doc)"
        );
    }

    #[test]
    fn test_color_conversions_and_alpha() {
        assert_eq!(
            convert_color("#3b82f6", TransformAction::ColorToRgb).expect("hex->rgb"),
            "rgb(59, 130, 246)"
        );
        assert_eq!(
            convert_color("rgb(59, 130, 246)", TransformAction::ColorToHex).expect("rgb->hex"),
            "#3B82F6"
        );
        assert_eq!(
            convert_color("#f00", TransformAction::ColorToHsl).expect("hex->hsl"),
            "hsl(0, 100%, 50%)"
        );
        assert_eq!(
            convert_color("hsl(240, 100%, 50%)", TransformAction::ColorToHex).expect("hsl->hex"),
            "#0000FF"
        );
        assert_eq!(
            convert_color("rgba(20, 20, 24, 0.50)", TransformAction::ColorToRgb).expect("rgba"),
            "rgba(20, 20, 24, 0.5)"
        );
        assert_eq!(
            convert_color("rgba(255, 0, 0, 0.5)", TransformAction::ColorToHex).expect("rgba->hex"),
            "#FF000080"
        );
        assert!(convert_color("not-a-color", TransformAction::ColorToHex).is_err());
    }

    #[test]
    fn test_merge_formats_and_save_content() {
        let items = vec![
            "alpha".to_string(),
            "beta, \"quoted\"".to_string(),
            "line1\nline2".to_string(),
        ];
        assert_eq!(
            merge_texts(&items, TransformAction::MergeNewlines).expect("newlines"),
            "alpha\nbeta, \"quoted\"\nline1\nline2"
        );
        assert_eq!(
            merge_texts(&items[..2], TransformAction::MergeNumbered).expect("numbered"),
            "1. alpha\n2. beta, \"quoted\""
        );
        assert_eq!(
            merge_texts(&items[..2], TransformAction::MergeBulleted).expect("bulleted"),
            "- alpha\n- beta, \"quoted\""
        );
        assert_eq!(
            merge_texts(&[items[0].clone(), items[2].clone()], TransformAction::MergeBlockquote)
                .expect("blockquote"),
            "> alpha\n>\n> line1\n> line2"
        );
        let json_out = merge_texts(&items[..2], TransformAction::MergeJsonArray).expect("json");
        let parsed: Vec<String> = serde_json::from_str(&json_out).expect("解析合并 JSON");
        assert_eq!(parsed, items[..2].to_vec());
        assert_eq!(
            merge_texts(&items, TransformAction::MergeCsvColumn).expect("csv"),
            "alpha\n\"beta, \"\"quoted\"\"\"\n\"line1\nline2\""
        );

        let single_json = prepare_save_text_content(
            &["{\"a\":1,\"b\":2}".to_string()],
            SaveFileFormat::Json,
        )
        .expect("单条 JSON 美化");
        assert!(single_json.contains("\n  \"a\": 1"));
    }
}
