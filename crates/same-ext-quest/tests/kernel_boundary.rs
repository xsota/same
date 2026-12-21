use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, process::Command};

const KERNEL: &[&str] = &[
    "same-core",
    "same-acp",
    "same-mcp",
    "same-agent",
    "same-ext-api",
    "same-ext-wasm",
    "same-ext-sdk",
    "same-ext-cli",
];
const QUEST_TABLES: &[&str] = &[
    "quests",
    "quest_plans",
    "quest_questions",
    "quest_runs",
    "party_members",
    "quest_tasks",
    "task_attempts",
    "quest_leader_events",
    "quest_member_instructions",
];
const QUEST_TOOLS: &[&str] = &[
    "quest_get",
    "quest_update_objective",
    "quest_propose_plan",
    "quest_request_input",
    "quest_submit_evaluation",
    "party_get_status",
    "party_send_message",
    "party_propose_member",
    "task_create",
    "task_update",
    "task_cancel",
    "task_get",
    "task_report_progress",
    "task_report_blocked",
    "task_complete",
];

struct Allowance {
    file: &'static str,
    reason: &'static str,
    matches: fn(&str, &str, &str, bool) -> bool,
}

const ALLOWLIST: &[Allowance] = &[
    Allowance {
        file: "same-core/src/mcp.rs",
        reason: "C-1: preserve the scope stored in mcp_servers and mcp_server_assignments",
        matches: |name, _, line, _| {
            matches!(name, "Quest" | "quest")
                && (line.trim() == "Quest," || line.contains("Self::Quest"))
        },
    },
    Allowance {
        file: "same-core/src/memory.rs",
        reason: "C-2: preserve the source kind stored in memories.source_kind",
        matches: |name, _, line, _| {
            matches!(name, "QuestExtracted" | "quest_extracted")
                && (line.trim() == "QuestExtracted," || line.contains("Self::QuestExtracted"))
        },
    },
    Allowance {
        file: "same-core/src/storage.rs",
        reason: "C-3: preserve the sessions column for v0.19 rollback",
        matches: session_column,
    },
    Allowance {
        file: "same-core/src/retention.rs",
        reason: "C-3: query the persisted sessions column used by v0.19",
        matches: session_column,
    },
    Allowance {
        file: "same-core/src/rebuild_sessions.sql",
        reason: "C-3: retain the persisted sessions column during the v10 rebuild",
        matches: |name, _, line, literal| {
            !literal && name == "quest_id" && line.trim() == "quest_id TEXT,"
        },
    },
    Allowance {
        file: "same-core/src/models.rs",
        reason: "C-3: preserve the serialized Session field name used by v0.19",
        matches: |name, _, line, literal| {
            literal && name == "quest_id" && line.contains("serde(rename")
        },
    },
    Allowance {
        file: "same-core/src/scratch.rs",
        reason: "C-4: preserve scratch paths recorded in existing databases",
        matches: |name, token, line, literal| {
            literal
                && name == "quests"
                && token == "quests"
                && line.contains("const SCRATCH_GROUPS_DIR")
        },
    },
    Allowance {
        file: "same-core/src/storage.rs",
        reason: "L-1: migrate member approval modes before removing legacy read-only workdir modes",
        matches: |name, token, _, literal| {
            literal
                && name == "party_members"
                && (token.contains("UPDATE party_members") && token.contains("mode = 'read_only'")
                    || (token.contains("sqlite_schema")
                        && token.contains("name = 'party_members'")))
        },
    },
    Allowance {
        file: "same-ext-wasm/src/package.rs",
        reason: "S-1: prevent third-party WASM tools from shadowing reserved native tool prefixes",
        matches: |name, token, line, literal| {
            literal
                && line.contains("RESERVED_PREFIXES")
                && matches!(name, "quest_" | "party_" | "task_")
                && matches!(token, "quest_" | "party_" | "task_")
        },
    },
];

fn session_column(name: &str, token: &str, _: &str, literal: bool) -> bool {
    literal && name == "quest_id" && token.split_whitespace().any(|word| word == "sessions")
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn forbidden(name: &str) -> bool {
    if QUEST_TABLES.contains(&name.to_ascii_lowercase().as_str()) {
        return true;
    }
    let mut words = Vec::new();
    let chars: Vec<_> = name.chars().collect();
    let mut start = 0;
    for (index, &c) in chars.iter().enumerate() {
        if c == '_' {
            words.push(
                chars[start..index]
                    .iter()
                    .collect::<String>()
                    .to_ascii_lowercase(),
            );
            start = index + 1;
        } else if index > start
            && c.is_uppercase()
            && (chars[index - 1].is_lowercase()
                || chars.get(index + 1).is_some_and(|next| next.is_lowercase()))
        {
            words.push(
                chars[start..index]
                    .iter()
                    .collect::<String>()
                    .to_ascii_lowercase(),
            );
            start = index;
        }
    }
    words.push(
        chars[start..]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase(),
    );
    words
        .iter()
        .any(|word| matches!(word.as_str(), "quest" | "quests"))
        || words.windows(2).any(|pair| {
            pair[0] == "party"
                && matches!(
                    pair[1].as_str(),
                    "leader" | "member" | "members" | "get" | "send" | "propose"
                )
        })
}

fn name_len(source: &str) -> usize {
    source.find(|c| !is_name_char(c)).unwrap_or(source.len())
}

// Return the contents and consumed byte length of a raw or ordinary string.
// Rust's byte/C prefixes are consumed as identifiers before the string.
fn string_token(source: &str) -> Option<(&str, usize, usize)> {
    if let Some(rest) = source.strip_prefix('r') {
        let hashes = rest.bytes().take_while(|&byte| byte == b'#').count();
        let body = rest[hashes..].strip_prefix('"')?;
        let end = format!("\"{}", "#".repeat(hashes));
        let close = body.find(&end)?;
        return Some((&body[..close], hashes + 2, hashes + 2 + close + end.len()));
    }
    let body = source.strip_prefix('"')?;
    let mut chars = body.char_indices();
    while let Some((index, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '"' => return Some((&body[..index], 1, index + 2)),
            _ => {}
        }
    }
    None
}

fn scan(source: &str, mut hit: impl FnMut(usize, &str, &str, bool)) {
    let mut offset = 0;
    while offset < source.len() {
        let rest = &source[offset..];
        if rest.starts_with("//") {
            offset += rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            let mut depth = 1;
            let mut bytes = rest.as_bytes()[2..].iter().peekable();
            let mut consumed = 2;
            while let Some(byte) = bytes.next() {
                consumed += 1;
                match (byte, bytes.peek()) {
                    (b'/', Some(b'*')) => depth += 1,
                    (b'*', Some(b'/')) => depth -= 1,
                    _ => continue,
                }
                bytes.next();
                consumed += 1;
                if depth == 0 {
                    break;
                }
            }
            offset += consumed;
        } else if let Some((token, prefix_len, consumed)) = string_token(rest) {
            let start = offset + prefix_len;
            if QUEST_TOOLS.contains(&token) && !forbidden(token) {
                hit(start, token, token, true);
            }
            let mut index = 0;
            while index < token.len() {
                let sub = &token[index..];
                let len = name_len(sub);
                if len == 0 {
                    index += sub.chars().next().unwrap().len_utf8();
                    continue;
                }
                let name = &sub[..len];
                if forbidden(name) {
                    hit(start + index, name, token, true);
                }
                index += len;
            }
            offset += consumed;
        } else if let Some(len) = char_literal_len(rest) {
            offset += len;
        } else {
            let len = name_len(rest);
            if len > 0 {
                let name = &rest[..len];
                // br# and cr# use the same raw-string syntax as r#.
                if matches!(name, "br" | "cr") && string_token(&rest[1..]).is_some() {
                    offset += 1;
                    continue;
                }
                if forbidden(name) {
                    hit(offset, name, name, false);
                }
                offset += len;
            } else {
                offset += rest.chars().next().unwrap().len_utf8();
            }
        }
    }
}

fn scan_sql(source: &str, mut hit: impl FnMut(usize, &str, &str, bool)) {
    let mut offset = 0;
    while offset < source.len() {
        let rest = &source[offset..];
        if rest.starts_with("--") {
            offset += rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            offset += rest.find("*/").map_or(rest.len(), |end| end + 2);
        } else if let Some(body) = rest.strip_prefix('\'') {
            let start = offset + 1;
            let bytes = body.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            let token = &body[..i];
            if QUEST_TOOLS.contains(&token) && !forbidden(token) {
                hit(start, token, token, true);
            }
            let mut index = 0;
            while index < token.len() {
                let sub = &token[index..];
                let len = name_len(sub);
                if len == 0 {
                    index += sub.chars().next().unwrap().len_utf8();
                    continue;
                }
                let name = &sub[..len];
                if forbidden(name) {
                    hit(start + index, name, token, true);
                }
                index += len;
            }
            offset += if i < bytes.len() { i + 2 } else { rest.len() };
        } else {
            let len = name_len(rest);
            if len > 0 {
                let name = &rest[..len];
                if forbidden(name) {
                    hit(offset, name, name, false);
                }
                offset += len;
            } else {
                offset += rest.chars().next().unwrap().len_utf8();
            }
        }
    }
}

fn char_literal_len(source: &str) -> Option<usize> {
    let body = source.strip_prefix('\'')?;
    let first = body.chars().next()?;
    let end = match body.strip_prefix('\\') {
        Some(escape) if escape.starts_with("u{") => escape.find('}')? + 2,
        Some(escape) if escape.starts_with('x') => 4,
        Some(escape) => escape.chars().next()?.len_utf8() + 1,
        None => first.len_utf8(),
    };
    body.get(end..)?.starts_with('\'').then_some(end + 2)
}

fn scan_dir(
    crates: &Path,
    directory: &Path,
    counts: &mut BTreeMap<String, usize>,
    used: &mut [usize],
) {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap())
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            scan_dir(crates, &path, counts, used);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "rs" || ext == "sql")
        {
            let name = path
                .strip_prefix(crates)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let is_sql = path.extension().is_some_and(|ext| ext == "sql");
            let source = fs::read_to_string(&path).unwrap();
            let mut on_hit = |offset: usize, symbol: &str, token: &str, literal: bool| {
                let line_start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
                let line_end =
                    offset + source[offset..].find('\n').unwrap_or(source.len() - offset);
                let line = &source[line_start..line_end];
                if let Some(index) = ALLOWLIST.iter().position(|entry| {
                    entry.file == name && (entry.matches)(symbol, token, line, literal)
                }) {
                    used[index] += 1;
                } else {
                    let line_number = source[..line_start]
                        .bytes()
                        .filter(|&byte| byte == b'\n')
                        .count()
                        + 1;
                    println!("{name}:{line_number}: {symbol}");
                    *counts.entry(name.clone()).or_default() += 1;
                }
            };
            if is_sql {
                scan_sql(&source, &mut on_hit);
            } else {
                scan(&source, &mut on_hit);
            }
        }
    }
}

fn count_forbidden_dependencies(repo: &Path) -> usize {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(repo)
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("parse cargo metadata");
    let packages = metadata["packages"].as_array().expect("workspace packages");
    let mut count = 0;
    for package in packages {
        let name = package["name"].as_str().unwrap_or_default();
        if !KERNEL.contains(&name) {
            continue;
        }
        if let Some(dependencies) = package["dependencies"].as_array() {
            for dependency in dependencies {
                if dependency["name"] == "same-ext-quest" {
                    println!("Forbidden dependency: {name} -> same-ext-quest");
                    count += 1;
                }
            }
        }
    }
    count
}

#[test]
fn report_kernel_boundary() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut counts = BTreeMap::new();
    let mut used = vec![0; ALLOWLIST.len()];
    for name in KERNEL {
        scan_dir(
            crates,
            &crates.join(name).join("src"),
            &mut counts,
            &mut used,
        );
    }
    for (name, count) in &counts {
        println!("{name}: {count} residual occurrences");
    }
    for crate_name in KERNEL {
        let prefix = format!("{crate_name}/");
        let count: usize = counts
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix))
            .map(|(_, count)| count)
            .sum();
        println!("{crate_name}: {count} occurrences outside the allowlist");
    }
    let mut unused = 0;
    for (entry, count) in ALLOWLIST.iter().zip(&used) {
        if *count == 0 {
            println!("Unused allowance: {} ({})", entry.file, entry.reason);
            unused += 1;
        }
    }
    let residual = counts.values().sum::<usize>();
    println!(
        "Residual Quest occurrences: {} ({} allowed)",
        residual,
        used.iter().sum::<usize>()
    );
    let forbidden_dependencies = count_forbidden_dependencies(crates.parent().unwrap());
    println!("Unused allowances: {unused}");
    println!("Forbidden Cargo dependencies: {forbidden_dependencies}");
    assert_eq!((residual, unused, forbidden_dependencies), (0, 0, 0));
}

#[test]
fn recognizes_symbols_and_literals_but_skips_rust_comments() {
    let source = r####"
        /// Quest
        /* Quest /* party_member */ quest */
        #[cfg(test)]
        fn test<'a>(_: &'a str) {
            let _ = ('"', request, UserQuestion, firstParty, task_get);
            let _ = QuestExtracted;
            let _ = partyMember;
            let _ = "https://example.invalid/quest";
            let _ = "task_get";
            let _ = "unrelated task_get diagnostic";
            let _ = r#"// quest_runs"#;
            let _ = br##"party_send_message"##;
            let _ = r"task_attempts";
            let _ = "SELECT * FROM task_attempts";
        }
        SELECT * FROM task_attempts;
    "####;
    let mut hits = Vec::new();
    scan(source, |offset, symbol, _, literal| {
        assert!(source[offset..].starts_with(symbol));
        hits.push((symbol.to_owned(), literal));
    });
    assert_eq!(
        hits.iter()
            .map(|(name, lit)| (name.as_str(), *lit))
            .collect::<Vec<_>>(),
        [
            ("QuestExtracted", false),
            ("partyMember", false),
            ("quest", true),
            ("task_get", true),
            ("quest_runs", true),
            ("party_send_message", true),
            ("task_attempts", true),
            ("task_attempts", true),
            ("task_attempts", false),
        ]
    );
}

#[test]
fn recognizes_sql_literals_and_skips_sql_comments() {
    let sql = "
        -- Quest migration comment with task_attempts
        /* party_member block comment */
        SELECT 'task_get', 'request';
        SELECT * FROM task_attempts;
    ";
    let mut hits = Vec::new();
    scan_sql(sql, |offset, symbol, _, literal| {
        assert!(sql[offset..].starts_with(symbol));
        hits.push((symbol.to_owned(), literal));
    });
    assert_eq!(
        hits.iter()
            .map(|(name, lit)| (name.as_str(), *lit))
            .collect::<Vec<_>>(),
        [("task_get", true), ("task_attempts", false)]
    );
}
