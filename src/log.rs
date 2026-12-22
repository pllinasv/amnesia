//! Reads Claude Code session logs (`~/.claude/projects/<project>/<session>.jsonl`).
//!
//! The format is not a public interface, so every field is treated as optional
//! and lines that do not parse are skipped.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde_json::Value;

/// What happened between two compactions, in log order.
#[derive(Debug, Clone)]
pub enum Event {
    /// Something a person typed.
    Human { uuid: String, text: String },
    /// A multiple-choice question and the answer the person picked.
    Answer {
        uuid: String,
        question: String,
        answer: String,
    },
    /// A tool call that finished.
    Tool {
        uuid: String,
        name: String,
        input: Value,
        output: String,
        /// Rough size of the result in tokens.
        tokens: usize,
        failed: bool,
    },
}

impl Event {
    pub fn uuid(&self) -> &str {
        match self {
            Event::Human { uuid, .. } | Event::Answer { uuid, .. } | Event::Tool { uuid, .. } => {
                uuid
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Compaction {
    pub auto: bool,
    pub timestamp: String,
    pub pre_tokens: u64,
    pub post_tokens: u64,
    pub summary: String,
    /// Messages carried over word for word.
    pub preserved: HashSet<String>,
    /// Files Claude Code attached again right after compacting.
    pub reattached: HashSet<String>,
    /// Everything since the previous compaction.
    pub events: Vec<Event>,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub project: String,
    pub modified: SystemTime,
    pub compactions: Vec<Compaction>,
    /// What happened after the last compaction.
    pub tail: Vec<Event>,
}

pub fn projects_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Ok(PathBuf::from(dir).join("projects"));
    }
    let home = std::env::home_dir().context("could not find your home directory")?;
    Ok(home.join(".claude").join("projects"))
}

/// Every session that was compacted at least once, newest first.
pub fn load_all(dir: &Path) -> Result<Vec<Session>> {
    let mut sessions = Vec::new();
    let projects = std::fs::read_dir(dir)
        .with_context(|| format!("no Claude Code logs found in {}", dir.display()))?;
    for project in projects.flatten() {
        let Ok(files) = std::fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            // One unreadable log should not hide the others.
            if let Ok(session) = load(&path)
                && !session.compactions.is_empty()
            {
                sessions.push(session);
            }
        }
    }
    sessions.sort_by_key(|s| std::cmp::Reverse(s.modified));
    Ok(sessions)
}

pub fn load(path: &Path) -> Result<Session> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let raw = String::from_utf8_lossy(&bytes);
    let id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let modified = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    Ok(parse(&raw, id, modified))
}

pub fn parse(raw: &str, id: String, modified: SystemTime) -> Session {
    let mut session = Session {
        id,
        title: String::new(),
        project: String::new(),
        modified,
        compactions: Vec::new(),
        tail: Vec::new(),
    };
    // Most sessions never compact. Skip the expensive part for them.
    if !raw.contains("compact_boundary") {
        return session;
    }

    let mut events: Vec<Event> = Vec::new();
    let mut calls: HashMap<String, (String, Value)> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();

    for line in raw.lines() {
        // Cheap filter: request dumps can be megabytes each and are not needed.
        if ![
            "\"user\"",
            "\"assistant\"",
            "\"system\"",
            "\"attachment\"",
            "\"ai-title\"",
        ]
        .iter()
        .any(|t| line.contains(t))
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        let uuid = text(&v["uuid"]);
        if !uuid.is_empty() && !seen.insert(uuid.clone()) {
            continue;
        }
        if session.project.is_empty()
            && let Some(cwd) = v["cwd"].as_str()
        {
            session.project = cwd
                .rsplit(['/', '\\'])
                .find(|p| !p.is_empty())
                .unwrap_or(cwd)
                .to_string();
        }

        match v["type"].as_str().unwrap_or_default() {
            "ai-title" => {
                if let Some(t) = v["aiTitle"].as_str().or(v["title"].as_str()) {
                    session.title = t.to_string();
                }
            }
            "system" if v["subtype"] == "compact_boundary" => {
                let m = &v["compactMetadata"];
                let kept = &m["preservedMessages"];
                drop_unfinished(&mut session.compactions, &mut events);
                session.compactions.push(Compaction {
                    auto: m["trigger"] != "manual",
                    timestamp: text(&v["timestamp"]),
                    pre_tokens: m["preTokens"].as_u64().unwrap_or(0),
                    post_tokens: m["postTokens"].as_u64().unwrap_or(0),
                    preserved: strings(&kept["uuids"])
                        .chain(strings(&kept["allUuids"]))
                        .collect(),
                    events: std::mem::take(&mut events),
                    ..Default::default()
                });
            }
            "assistant" => {
                for block in v["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_use" {
                        calls.insert(
                            text(&block["id"]),
                            (text(&block["name"]), block["input"].clone()),
                        );
                    }
                }
            }
            "attachment" => read_attachment(&v, uuid, &mut session, &mut events),
            "user" => {
                if v["isCompactSummary"].as_bool() == Some(true) {
                    if let Some(c) = session.compactions.last_mut() {
                        c.summary =
                            strip_block(&content_text(&v["message"]["content"]), "system-reminder");
                    }
                } else {
                    read_user(&v, uuid, &mut calls, &mut events);
                }
            }
            _ => {}
        }
    }
    drop_unfinished(&mut session.compactions, &mut events);
    session.tail = events;
    session
}

/// A boundary whose summary was never written cannot be judged, so its events
/// are treated as part of the next stretch.
fn drop_unfinished(compactions: &mut Vec<Compaction>, events: &mut Vec<Event>) {
    if let Some(c) = compactions.pop_if(|c| c.summary.is_empty()) {
        let later = std::mem::replace(events, c.events);
        events.extend(later);
    }
}

/// Characters / 4 for text. Images are stored as base64, so they get a flat guess.
fn estimate_tokens(content: &Value) -> usize {
    const IMAGE: usize = 1500;
    let images = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "image")
        .count();
    content_text(content).chars().count() / 4 + images * IMAGE
}

fn read_attachment(v: &Value, uuid: String, session: &mut Session, events: &mut Vec<Event>) {
    let a = &v["attachment"];
    match a["type"].as_str().unwrap_or_default() {
        // Attachments written before anything else happens come from the compaction.
        "file" | "compact_file_reference" if events.is_empty() => {
            if let (Some(c), Some(name)) = (session.compactions.last_mut(), a["filename"].as_str())
            {
                c.reattached.insert(name.to_string());
            }
        }
        // Messages typed while Claude was busy are stored here, not as user messages.
        "queued_command" if a["origin"]["kind"] == "human" => {
            push_human(uuid, &content_text(&a["prompt"]), events);
        }
        _ => {}
    }
}

fn read_user(
    v: &Value,
    uuid: String,
    calls: &mut HashMap<String, (String, Value)>,
    events: &mut Vec<Event>,
) {
    let content = &v["message"]["content"];
    let mut had_result = false;
    for block in content.as_array().into_iter().flatten() {
        if block["type"] != "tool_result" {
            continue;
        }
        had_result = true;
        let Some((name, input)) = calls.remove(block["tool_use_id"].as_str().unwrap_or_default())
        else {
            continue;
        };
        if let Some(answers) = v["toolUseResult"]["answers"].as_object() {
            for (question, answer) in answers {
                events.push(Event::Answer {
                    uuid: uuid.clone(),
                    question: question.clone(),
                    answer: answer
                        .as_str()
                        .map_or_else(|| answer.to_string(), str::to_string),
                });
            }
            continue;
        }
        let output = content_text(&block["content"]);
        // Rejecting a tool call can carry an instruction.
        if let Some((_, said)) = output.split_once("the user said:") {
            push_human(uuid.clone(), said, events);
            continue;
        }
        events.push(Event::Tool {
            uuid: uuid.clone(),
            name,
            input,
            tokens: estimate_tokens(&block["content"]),
            failed: block["is_error"].as_bool() == Some(true),
            output,
        });
    }
    if had_result || v["isMeta"].as_bool() == Some(true) {
        return;
    }
    // Older logs have no origin; newer ones mark notifications and other agents.
    if v["origin"]["kind"].as_str().is_some_and(|k| k != "human") {
        return;
    }
    push_human(uuid, &content_text(content), events);
}

fn push_human(uuid: String, raw: &str, events: &mut Vec<Event>) {
    let mut t = raw.to_string();
    if t.contains("<command-name>") {
        // A slash command: only what was typed after it matters.
        t = between(&t, "<command-args>", "</command-args>")
            .unwrap_or_default()
            .to_string();
    }
    for tag in [
        "system-reminder",
        "pasted_content",
        "local-command-stdout",
        "local-command-stderr",
        "local-command-caveat",
        "bash-input",
        "bash-stdout",
        "bash-stderr",
        "task-notification",
    ] {
        t = strip_block(&t, tag);
    }
    let t = t.trim();
    if t.is_empty() || t.starts_with("[Request interrupted") {
        return;
    }
    events.push(Event::Human {
        uuid,
        text: t.to_string(),
    });
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn strings(v: &Value) -> impl Iterator<Item = String> + '_ {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
}

fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = s.find(open)? + open.len();
    let end = s[start..].find(close)? + start;
    Some(&s[start..end])
}

/// Removes every `<tag ...>...</tag>` block.
fn strip_block(s: &str, tag: &str) -> String {
    let (open, close) = (format!("<{tag}"), format!("</{tag}"));
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find(&open) {
        let Some(end) = rest[start..].find(&close) else {
            break;
        };
        let after = start + end;
        let Some(gt) = rest[after..].find('>') else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[after + gt + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_blocks_and_keeps_the_rest() {
        assert_eq!(
            strip_block("a <x id=\"1\">hidden</x id=\"1\"> b <x>c</x>!", "x"),
            "a  b !"
        );
        assert_eq!(strip_block("a <x>unclosed", "x"), "a <x>unclosed");
    }

    #[test]
    fn demo_log_parses() {
        let s = crate::demo();
        assert_eq!(s.compactions.len(), 2);
        assert_eq!(s.project, "shop-api");
        assert!(
            s.compactions[0].events.iter().any(
                |e| matches!(e, Event::Human { text, .. } if text.contains("queued while busy"))
            )
        );
        assert!(
            s.compactions[0]
                .events
                .iter()
                .any(|e| matches!(e, Event::Answer { .. }))
        );
    }

    #[test]
    fn broken_lines_are_skipped() {
        let s = parse(
            "compact_boundary\n{\"type\":\"user\"\n",
            "x".into(),
            SystemTime::now(),
        );
        assert!(s.compactions.is_empty());
    }
}
