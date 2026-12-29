//! 终端文本提炼：纯函数，供历史过滤、可读性抽屉、AI 上下文与大输出保护复用。

pub(super) const FIND_HISTORY_LIMIT: usize = 8;
pub(super) const MAX_LINE_CHARS: usize = 512;
pub(super) const PRESET_KEYWORDS: [&str; 8] = [
    "error",
    "failed",
    "panic",
    "fatal",
    "denied",
    "timeout",
    "refused",
    "exception",
];
pub(super) const MAX_CUSTOM_KEYWORDS: usize = 12;
pub(super) const MAX_KEYWORD_CHARS: usize = 32;
pub(super) const READER_MATCH_LIMIT: usize = 40;
pub(super) const READER_LINK_LIMIT: usize = 60;
pub(super) const OUTPUT_CHUNK_BYTES: usize = 64 * 1024;
pub(super) const OUTPUT_MAX_PENDING: usize = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------
// 搜索历史与命令历史
// ---------------------------------------------------------------------------

/// 最新搜索排最前，去重后最多保留 8 条。
pub(super) fn push_find_history(list: &mut Vec<String>, keyword: &str) {
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return;
    }
    list.retain(|item| item != keyword);
    list.insert(0, keyword.to_owned());
    list.truncate(FIND_HISTORY_LIMIT);
}

/// 粘贴的超长行、含 NUL 的行不写入命令历史，避免把大段输出误当命令。
pub(super) fn rememberable(line: &str) -> bool {
    let chars = line.chars().count();
    chars > 0 && chars <= MAX_LINE_CHARS && !line.contains('\0')
}

/// 子序列模糊匹配（大小写不敏感）；空查询匹配全部。
pub(super) fn fuzzy_match(query: &str, candidate: &str) -> bool {
    let needle: Vec<char> = query.trim().to_lowercase().chars().collect();
    if needle.is_empty() {
        return true;
    }
    let mut index = 0;
    for c in candidate.to_lowercase().chars() {
        if c == needle[index] {
            index += 1;
            if index == needle.len() {
                return true;
            }
        }
    }
    false
}

pub(super) fn filter_history(lines: &[String], query: &str) -> Vec<String> {
    lines
        .iter()
        .filter(|line| fuzzy_match(query, line))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// AI 上下文
// ---------------------------------------------------------------------------

pub(super) fn tail_lines(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max);
    lines[start..].join("\n")
}

// ---------------------------------------------------------------------------
// 关键词规则
// ---------------------------------------------------------------------------

/// 输入可以是逗号 / 空白分隔，或 JSON 字符串数组（["oom", "disk full"]）。
pub(super) fn parse_keyword_rules(input: &str) -> Vec<String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let candidates: Vec<String> = if raw.starts_with('[') {
        match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(serde_json::Value::Array(items)) => items
                .into_iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect(),
            _ => return Vec::new(),
        }
    } else if raw.contains([',', ';']) {
        raw.split([';', ','])
            .filter(|part| !part.trim().is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        raw.split_whitespace().map(str::to_owned).collect()
    };
    let mut out: Vec<String> = Vec::new();
    for candidate in candidates {
        let cleaned: String = candidate
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_KEYWORD_CHARS)
            .collect();
        let word = cleaned.trim().to_lowercase();
        if word.is_empty() || PRESET_KEYWORDS.contains(&word.as_str()) || out.contains(&word) {
            continue;
        }
        out.push(word);
        if out.len() >= MAX_CUSTOM_KEYWORDS {
            break;
        }
    }
    out
}

pub(super) fn keyword_counts(text: &str, custom: &[String]) -> Vec<(String, usize)> {
    let lower = text.to_lowercase();
    let mut rules: Vec<String> = PRESET_KEYWORDS
        .iter()
        .map(|word| (*word).to_owned())
        .collect();
    for word in custom {
        let word = word.to_lowercase();
        if !word.is_empty() && !rules.contains(&word) {
            rules.push(word);
        }
    }
    rules
        .into_iter()
        .filter_map(|word| {
            let count = lower.matches(&word).count();
            (count > 0).then_some((word, count))
        })
        .collect()
}

fn excerpt(line: &str, max: usize) -> String {
    let trimmed = line.trim_end();
    if trimmed.chars().count() <= max {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

/// 返回 1 起始行号与截断摘录。
pub(super) fn lines_with_keyword(text: &str, keyword: &str, limit: usize) -> Vec<(usize, String)> {
    let keyword = keyword.trim().to_lowercase();
    if keyword.is_empty() || limit == 0 {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .filter(|(_, line)| line.to_lowercase().contains(&keyword))
        .map(|(index, line)| (index + 1, excerpt(line, 96)))
        .take(limit)
        .collect()
}

// ---------------------------------------------------------------------------
// 地址与压缩包识别
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LinkKind {
    Url,
    Address,
    Archive,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct LinkItem {
    pub(super) kind: LinkKind,
    pub(super) text: String,
}

const ARCHIVE_EXTS: [&str; 12] = [
    ".tar.gz", ".tar.xz", ".tar.bz2", ".tgz", ".tbz2", ".txz", ".zip", ".7z", ".rar", ".gz", ".xz",
    ".zst",
];

fn is_ipv4_port(token: &str) -> bool {
    let (host, port) = match token.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (token, None),
    };
    if let Some(port) = port
        && (port.is_empty()
            || port.len() > 5
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u32>().map_or(true, |p| p == 0 || p > 65_535))
    {
        return false;
    }
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 3
                && part.bytes().all(|b| b.is_ascii_digit())
                && (*part == "0" || !part.starts_with('0'))
                && part.parse::<u16>().is_ok_and(|n| n <= 255)
        })
}

fn is_archive(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    ARCHIVE_EXTS
        .iter()
        .any(|ext| lower.len() > ext.len() && lower.ends_with(ext))
}

fn trim_token(token: &str) -> &str {
    token.trim_matches(|c: char| matches!(c, '.' | ',' | ':' | ';' | '!' | '?' | '"' | '\''))
}

/// 从任意终端文本里识别 URL、IPv4[:port] 与压缩包路径，按出现顺序去重。
pub(super) fn extract_links(text: &str, limit: usize) -> Vec<LinkItem> {
    if limit == 0 {
        return Vec::new();
    }
    let mut out: Vec<LinkItem> = Vec::new();
    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'
            )
    }) {
        let token = trim_token(raw);
        if token.is_empty() {
            continue;
        }
        let kind = if token.starts_with("http://") || token.starts_with("https://") {
            if token.len() <= 8 {
                continue;
            }
            LinkKind::Url
        } else if is_ipv4_port(token) {
            LinkKind::Address
        } else if is_archive(token) {
            LinkKind::Archive
        } else {
            continue;
        };
        if out.iter().any(|item| item.text == token) {
            continue;
        }
        out.push(LinkItem {
            kind,
            text: token.to_owned(),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 大输出保护
// ---------------------------------------------------------------------------

/// 返回本批可直接接收的字节数；超过上限的字节被丢弃。
pub(super) fn accept_output(pending: usize, incoming: usize) -> usize {
    if pending >= OUTPUT_MAX_PENDING {
        0
    } else {
        incoming.min(OUTPUT_MAX_PENDING - pending)
    }
}

/// 每帧最多写入的字节数。
pub(super) fn drain_len(pending: usize) -> usize {
    pending.min(OUTPUT_CHUNK_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_history_dedupes_and_keeps_latest() {
        let mut list = Vec::new();
        for keyword in ["a", "b", "c", "b", "d", "e", "f", "g", "h", "i", "j"] {
            push_find_history(&mut list, keyword);
        }
        assert_eq!(list.len(), FIND_HISTORY_LIMIT);
        assert_eq!(list[0], "j");
        assert_eq!(list[1], "i");
        assert!(!list.iter().any(|item| item == "a" || item == "c"));
        assert!(list.iter().any(|item| item == "b"));
        push_find_history(&mut list, "  ");
        assert_eq!(list.len(), FIND_HISTORY_LIMIT);
        push_find_history(&mut list, " i ");
        assert_eq!(list[0], "i");
        assert_eq!(list.iter().filter(|item| *item == "i").count(), 1);
    }

    #[test]
    fn rememberable_rejects_oversized_and_nul_lines() {
        assert!(rememberable("ls -lah"));
        assert!(!rememberable(""));
        assert!(!rememberable(&"x".repeat(MAX_LINE_CHARS + 1)));
        assert!(rememberable(&"x".repeat(MAX_LINE_CHARS)));
        assert!(!rememberable("bad\0line"));
    }

    #[test]
    fn fuzzy_and_filter_history_match_subsequences() {
        assert!(fuzzy_match("", "anything"));
        assert!(fuzzy_match("slh", "systemctl --failed -lah"));
        assert!(!fuzzy_match("xyz", "systemctl --failed"));
        assert!(fuzzy_match("DOCK", "docker ps -a"));
        let lines = vec![
            "systemctl status nginx".to_owned(),
            "docker ps -a".to_owned(),
            "journalctl -n 50".to_owned(),
        ];
        assert_eq!(filter_history(&lines, "dcp"), vec!["docker ps -a"]);
        assert_eq!(filter_history(&lines, "").len(), 3);
        assert!(filter_history(&lines, "zzz").is_empty());
    }

    #[test]
    fn tail_lines_keeps_last_n_and_handles_edges() {
        assert_eq!(tail_lines("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(tail_lines("a\nb", 5), "a\nb");
        assert_eq!(tail_lines("", 5), "");
        assert_eq!(tail_lines("a\nb", 0), "");
        let many: String = (1..=600).map(|n| format!("line-{n}\n")).collect();
        let tail = tail_lines(&many, 500);
        assert_eq!(tail.lines().count(), 500);
        assert!(tail.starts_with("line-101\n"));
        assert!(tail.ends_with("line-600"));
    }

    #[test]
    fn keyword_rules_accept_csv_and_json_and_normalize() {
        assert_eq!(
            parse_keyword_rules("OOM, disk full;  retry,oom"),
            vec![
                "oom".to_string(),
                "disk full".to_string(),
                "retry".to_string()
            ]
        );
        assert_eq!(
            parse_keyword_rules(r#"["segfault","ERROR","disk full"]"#),
            vec!["segfault".to_string(), "disk full".to_string()]
        );
        assert!(parse_keyword_rules("error").is_empty());
        assert!(parse_keyword_rules("[not json").is_empty());
        assert!(parse_keyword_rules("").is_empty());
        let many = (0..30)
            .map(|n| format!("word{n}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(parse_keyword_rules(&many).len(), MAX_CUSTOM_KEYWORDS);
        let long = "y".repeat(100);
        assert_eq!(
            parse_keyword_rules(&long)[0].chars().count(),
            MAX_KEYWORD_CHARS
        );
    }

    #[test]
    fn keyword_counts_and_matches_include_line_numbers() {
        let text = "Error: disk full\nok\nanother error and ERROR\nfailed to retry\n";
        let counts = keyword_counts(text, &["disk".to_string(), "retry".to_string()]);
        assert_eq!(
            counts,
            vec![
                ("error".to_string(), 3),
                ("failed".to_string(), 1),
                ("disk".to_string(), 1),
                ("retry".to_string(), 1),
            ]
        );
        let matches = lines_with_keyword(text, "ERROR", 10);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].0, 1);
        assert!(matches[0].1.starts_with("Error: disk full"));
        assert_eq!(matches[1].0, 3);
        assert!(lines_with_keyword(text, "   ", 5).is_empty());
        assert!(lines_with_keyword(text, "", 5).is_empty());
        let long = format!("{}needle{}", "a".repeat(120), "b".repeat(20));
        let cut = lines_with_keyword(&long, "needle", 5);
        assert_eq!(cut.len(), 1);
        assert!(cut[0].1.ends_with('…'));
    }

    #[test]
    fn extracts_urls_addresses_and_archives_in_order() {
        let text = "GET https://example.com/a?x=1, from 10.0.0.8:8080.\n\
                    backup -> /var/backups/site-2026.tar.gz and app.zip (old)\n\
                    see http://192.168.1.1/ and 192.168.1.1 again\n\
                    not ip 1.2.3.4.5 or 01.2.3.4 or 999.1.1.1 or 1.2.3.4:99999\n\
                    version v1.2.3.4 ignore, file .gz ignore, README.md ignore\n";
        let links = extract_links(text, 60);
        let pairs: Vec<(LinkKind, &str)> = links
            .iter()
            .map(|item| (item.kind, item.text.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (LinkKind::Url, "https://example.com/a?x=1"),
                (LinkKind::Address, "10.0.0.8:8080"),
                (LinkKind::Archive, "/var/backups/site-2026.tar.gz"),
                (LinkKind::Archive, "app.zip"),
                (LinkKind::Url, "http://192.168.1.1/"),
                (LinkKind::Address, "192.168.1.1"),
            ]
        );
        assert_eq!(extract_links(text, 2).len(), 2);
        assert!(extract_links("", 10).is_empty());
        assert!(extract_links("http://", 10).is_empty());
        let wrapped = extract_links("[10.1.2.3:443] <https://a.test/x> 'data.tar.xz';", 10);
        assert_eq!(wrapped.len(), 3);
        assert_eq!(wrapped[0].text, "10.1.2.3:443");
        assert_eq!(wrapped[1].text, "https://a.test/x");
        assert_eq!(wrapped[2].text, "data.tar.xz");
    }

    #[test]
    fn output_budget_and_chunk_sizes_are_bounded() {
        assert_eq!(accept_output(0, 1024), 1024);
        assert_eq!(accept_output(OUTPUT_MAX_PENDING - 10, 1024), 10);
        assert_eq!(accept_output(OUTPUT_MAX_PENDING, 1024), 0);
        assert_eq!(accept_output(OUTPUT_MAX_PENDING + 5, 1024), 0);
        assert_eq!(drain_len(OUTPUT_CHUNK_BYTES * 3 + 1), OUTPUT_CHUNK_BYTES);
        assert_eq!(drain_len(10), 10);
        assert_eq!(drain_len(0), 0);
    }
}
