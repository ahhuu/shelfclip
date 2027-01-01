//! 本地隐私敏感嗅探与打码引擎（8 类内置规则 + 用户自定义正则）
//!
//! 说明：Rust regex crate 不支持前后环视，所有数字边界均由显式字节检查函数完成，
//! 身份证采用 GB 11643-1999 校验位验证、银行卡采用 Luhn 校验以大幅降低误报。

use crate::db::models::RuleRecord;
use regex::Regex;
use std::borrow::Cow;
use std::sync::OnceLock;

/// 敏感嗅探与脱敏结果
#[derive(Debug, Clone)]
pub struct RedactionResult {
    pub has_sensitive: bool,
    pub matched_tags: Vec<String>,
    pub redacted_text: String,
}

fn private_key_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
            .unwrap_or_else(|_| unreachable!())
    })
}

fn cloud_key_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b(?:sk-(?:proj-)?[A-Za-z0-9_-]{16,}|gh[po]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{16,}|AIza[0-9A-Za-z_-]{20,})\b",
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

fn bearer_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(Bearer\s+)([A-Za-z0-9._~+/=-]{16,})").unwrap_or_else(|_| unreachable!())
    })
}

fn jwt_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")
            .unwrap_or_else(|_| unreachable!())
    })
}

fn secret_kv_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(api[_-]?key|secret(?:[_-]?key)?|access[_-]?token|password)\s*([:=])\s*(["']?)([^\s"',;]{6,})(["']?)"#,
        )
        .unwrap_or_else(|_| unreachable!())
    })
}

fn id_card_candidate_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\d{17}[\dXx]").unwrap_or_else(|_| unreachable!()))
}

fn bank_card_candidate_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[3456]\d{12,18}").unwrap_or_else(|_| unreachable!()))
}

fn phone_cn_candidate_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"1[3-9]\d{9}").unwrap_or_else(|_| unreachable!()))
}

fn email_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b([A-Za-z0-9._%+-]{1,64})@([A-Za-z0-9.-]+\.[A-Za-z]{2,})\b")
            .unwrap_or_else(|_| unreachable!())
    })
}

fn win_user_path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)([A-Z]:\\Users\\)([^\\/:*?\x22<>|\r\n]+)").unwrap_or_else(|_| unreachable!())
    })
}

/// 检查匹配片段前后是否均为非数字边界（替代不支持的环视正则）
fn has_non_digit_boundaries(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let left_ok = start == 0 || !bytes[start - 1].is_ascii_digit();
    let right_ok = end >= bytes.len() || !bytes[end].is_ascii_digit();
    left_ok && right_ok
}

/// 验证 18 位中国大陆居民身份证 GB 11643-1999 校验位
pub fn is_valid_cn_id_card(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    if bytes.len() != 18 {
        return false;
    }
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK_CHARS: [u8; 11] = [b'1', b'0', b'X', b'9', b'8', b'7', b'6', b'5', b'4', b'3', b'2'];

    let mut sum = 0u32;
    for (idx, &b) in bytes[..17].iter().enumerate() {
        if !b.is_ascii_digit() {
            return false;
        }
        sum += ((b - b'0') as u32) * WEIGHTS[idx];
    }
    let expected = CHECK_CHARS[(sum % 11) as usize];
    bytes[17].to_ascii_uppercase() == expected
}

/// 验证银行卡号 Luhn 校验算法
pub fn is_valid_luhn(digits: &str) -> bool {
    let bytes = digits.as_bytes();
    if !(13..=19).contains(&bytes.len()) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &b in bytes.iter().rev() {
        if !b.is_ascii_digit() {
            return false;
        }
        let mut val = (b - b'0') as u32;
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum % 10 == 0
}

/// 保留前缀和末尾 4 字符的掩码打码
fn mask_secret_keep_tail(secret: &str) -> String {
    let char_count = secret.chars().count();
    if char_count <= 8 {
        return "****".to_string();
    }
    let prefix: String = secret.chars().take(4).collect();
    let tail: String = secret.chars().skip(char_count - 4).collect();
    format!("{prefix}****{tail}")
}

/// 仅对通过谓词函数的正则匹配执行替换
fn replace_checked<F, M>(text: &str, re: &Regex, mut accept: F, mut mask: M) -> (String, bool)
where
    F: FnMut(&str, usize, usize) -> bool,
    M: FnMut(&str) -> String,
{
    let mut out = String::with_capacity(text.len());
    let mut last_end = 0usize;
    let mut changed = false;

    for m in re.find_iter(text) {
        if accept(m.as_str(), m.start(), m.end()) {
            out.push_str(&text[last_end..m.start()]);
            out.push_str(&mask(m.as_str()));
            last_end = m.end();
            changed = true;
        }
    }
    if !changed {
        return (text.to_string(), false);
    }
    out.push_str(&text[last_end..]);
    (out, true)
}

fn push_unique_tag(tags: &mut Vec<String>, tag: &str) {
    if !tags.iter().any(|existing| existing == tag) {
        tags.push(tag.to_string());
    }
}

/// 按启用规则执行本地敏感嗅探与打码
pub fn inspect_and_redact(text: &str, enabled_rules: &[RuleRecord]) -> RedactionResult {
    let mut current = text.to_string();
    let mut matched_tags = Vec::new();

    for rule in enabled_rules {
        if !rule.enabled {
            continue;
        }
        match rule.pattern.as_str() {
            "builtin:private_key" => {
                let replaced = private_key_regex().replace_all(&current, "[REDACTED PRIVATE KEY]");
                if let Cow::Owned(next) = replaced {
                    current = next;
                    push_unique_tag(&mut matched_tags, "private_key");
                }
            }
            "builtin:cloud_key" => {
                let mut hit = false;
                let replaced = cloud_key_regex().replace_all(&current, |caps: &regex::Captures<'_>| {
                    hit = true;
                    mask_secret_keep_tail(&caps[0])
                });
                if hit {
                    current = replaced.into_owned();
                    push_unique_tag(&mut matched_tags, "cloud_key");
                }
            }
            "builtin:generic_token" => {
                let mut hit = false;
                let r1 = bearer_regex().replace_all(&current, |caps: &regex::Captures<'_>| {
                    hit = true;
                    format!("{}{}", &caps[1], mask_secret_keep_tail(&caps[2]))
                });
                if hit {
                    current = r1.into_owned();
                }

                let mut jwt_hit = false;
                let r2 = jwt_regex().replace_all(&current, |caps: &regex::Captures<'_>| {
                    jwt_hit = true;
                    mask_secret_keep_tail(&caps[0])
                });
                if jwt_hit {
                    current = r2.into_owned();
                    hit = true;
                }

                let mut kv_hit = false;
                let r3 = secret_kv_regex().replace_all(&current, |caps: &regex::Captures<'_>| {
                    kv_hit = true;
                    format!("{}{}{}{}{}", &caps[1], &caps[2], &caps[3], "****", &caps[5])
                });
                if kv_hit {
                    current = r3.into_owned();
                    hit = true;
                }

                if hit {
                    push_unique_tag(&mut matched_tags, "generic_token");
                }
            }
            "builtin:id_card_cn" => {
                let snapshot = current.clone();
                let (next, hit) = replace_checked(
                    &snapshot,
                    id_card_candidate_regex(),
                    |val, s, e| has_non_digit_boundaries(&snapshot, s, e) && is_valid_cn_id_card(val),
                    |val| format!("{}**********{}", &val[..4], &val[14..]),
                );
                if hit {
                    current = next;
                    push_unique_tag(&mut matched_tags, "id_card_cn");
                }
            }
            "builtin:bank_card" => {
                let snapshot = current.clone();
                let (next, hit) = replace_checked(
                    &snapshot,
                    bank_card_candidate_regex(),
                    |val, s, e| has_non_digit_boundaries(&snapshot, s, e) && is_valid_luhn(val),
                    |val| format!("{}****{}", &val[..4], &val[val.len() - 4..]),
                );
                if hit {
                    current = next;
                    push_unique_tag(&mut matched_tags, "bank_card");
                }
            }
            "builtin:phone_cn" => {
                let snapshot = current.clone();
                let (next, hit) = replace_checked(
                    &snapshot,
                    phone_cn_candidate_regex(),
                    |_val, s, e| has_non_digit_boundaries(&snapshot, s, e),
                    |val| format!("{}****{}", &val[..3], &val[7..]),
                );
                if hit {
                    current = next;
                    push_unique_tag(&mut matched_tags, "phone_cn");
                }
            }
            "builtin:email" => {
                let mut hit = false;
                let replaced = email_regex().replace_all(&current, |caps: &regex::Captures<'_>| {
                    hit = true;
                    let local = &caps[1];
                    let domain = &caps[2];
                    let keep: String = local.chars().take(2).collect();
                    format!("{keep}***@{domain}")
                });
                if hit {
                    current = replaced.into_owned();
                    push_unique_tag(&mut matched_tags, "email");
                }
            }
            "builtin:win_user_path" => {
                let mut hit = false;
                let replaced = win_user_path_regex().replace_all(&current, |caps: &regex::Captures<'_>| {
                    let prefix = &caps[1];
                    let user = &caps[2];
                    if matches!(
                        user.to_ascii_lowercase().as_str(),
                        "public" | "default" | "all users" | "default user" | "<user>"
                    ) {
                        caps[0].to_string()
                    } else {
                        hit = true;
                        format!("{prefix}<USER>")
                    }
                });
                if hit {
                    current = replaced.into_owned();
                    push_unique_tag(&mut matched_tags, "win_user_path");
                }
            }
            custom_pattern => {
                // 用户自定义正则：非法语法仅记警告跳过，绝不导致崩溃
                if rule.builtin {
                    continue;
                }
                match Regex::new(custom_pattern) {
                    Ok(re) => {
                        if let Cow::Owned(next) = re.replace_all(&current, "***") {
                            current = next;
                            push_unique_tag(&mut matched_tags, &format!("custom:{}", rule.id));
                        }
                    }
                    Err(err) => {
                        tracing::warn!(rule_id = %rule.id, error = %err, "自定义脱敏正则无效，已跳过");
                    }
                }
            }
        }
    }

    RedactionResult {
        has_sensitive: !matched_tags.is_empty(),
        matched_tags,
        redacted_text: current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin_rules_all() -> Vec<RuleRecord> {
        let items = [
            ("r1", "builtin:private_key"),
            ("r2", "builtin:cloud_key"),
            ("r3", "builtin:generic_token"),
            ("r4", "builtin:id_card_cn"),
            ("r5", "builtin:bank_card"),
            ("r6", "builtin:phone_cn"),
            ("r7", "builtin:email"),
            ("r8", "builtin:win_user_path"),
        ];
        items
            .into_iter()
            .map(|(id, pattern)| RuleRecord {
                id: id.to_string(),
                kind: "redact".to_string(),
                name: id.to_string(),
                pattern: pattern.to_string(),
                enabled: true,
                builtin: true,
            })
            .collect()
    }

    #[test]
    fn test_all_builtin_redaction_rules() {
        let rules = builtin_rules_all();
        let sample = concat!(
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAK\n-----END RSA PRIVATE KEY-----\n",
            "key=sk-1234567890abcdefghijklmnop\n",
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz1234\n",
            "id=11010519491231002X\n",
            "card=6222020200112233449\n",
            "phone=13800138000\n",
            "mail=alice.smith@example.com\n",
            "path=C:\\Users\\hhgg\\AppData\\Local\\ShelfClip"
        );
        let res = inspect_and_redact(sample, &rules);
        assert!(res.has_sensitive);
        assert!(res.matched_tags.contains(&"private_key".to_string()));
        assert!(res.matched_tags.contains(&"cloud_key".to_string()));
        assert!(res.matched_tags.contains(&"generic_token".to_string()));
        assert!(res.matched_tags.contains(&"id_card_cn".to_string()));
        assert!(res.matched_tags.contains(&"phone_cn".to_string()));
        assert!(res.matched_tags.contains(&"email".to_string()));
        assert!(res.matched_tags.contains(&"win_user_path".to_string()));
        assert!(!res.redacted_text.contains("MIIEowIBAAK"));
        assert!(!res.redacted_text.contains("13800138000"));
        assert!(res.redacted_text.contains("C:\\Users\\<USER>\\AppData"));
    }

    #[test]
    fn test_false_positive_guards() {
        let rules = builtin_rules_all();
        // 非法校验位 18 位数字、非 Luhn 16 位数字、Public 路径均不应误报
        assert!(!is_valid_cn_id_card("110105194912310021"));
        assert!(!is_valid_luhn("4111111111111112"));
        assert!(is_valid_luhn("4111111111111111"));

        let benign = "order=110105194912310021 ts=1798646230005 card=4111111111111112 dir=C:\\Users\\Public\\Documents";
        let res = inspect_and_redact(benign, &rules);
        assert!(!res.has_sensitive, "不应误报: {:?}", res.matched_tags);
    }

    #[test]
    fn test_custom_rule_and_invalid_regex_tolerance() {
        let rules = vec![
            RuleRecord {
                id: "bad".to_string(),
                kind: "redact".to_string(),
                name: "bad".to_string(),
                pattern: "([unclosed".to_string(),
                enabled: true,
                builtin: false,
            },
            RuleRecord {
                id: "proj_code".to_string(),
                kind: "redact".to_string(),
                name: "proj".to_string(),
                pattern: r"PRJ-\d{4}".to_string(),
                enabled: true,
                builtin: false,
            },
        ];
        let res = inspect_and_redact("ticket PRJ-2026 opened", &rules);
        assert!(res.has_sensitive);
        assert_eq!(res.redacted_text, "ticket *** opened");
    }
}
