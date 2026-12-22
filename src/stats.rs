//! Does Claude reopen more files after a compaction than it normally does?
//!
//! Reopening files is ordinary work, so counts after a compaction mean little
//! alone. Every other point in the same sessions serves as the comparison.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::log::{Event, Session};

/// How many tool calls after each point are examined.
pub const AHEAD: usize = 30;
/// A file counts as already seen if it was viewed this many calls before.
const BEHIND: usize = 120;

#[derive(Debug, Default, Clone, Serialize)]
pub struct Average {
    pub points: usize,
    pub files: f64,
    pub tokens: f64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Reopened {
    pub after_compaction: Average,
    pub ordinary: Average,
}

struct Call<'a> {
    uuid: &'a str,
    views: HashSet<String>,
    writes: HashSet<String>,
    tokens: usize,
}

pub fn measure(sessions: &[Session]) -> Reopened {
    let (mut real, mut ordinary) = (Vec::new(), Vec::new());
    // Forked sessions repeat the history they started from.
    let mut seen = HashSet::new();
    for session in sessions {
        let mut calls = Vec::new();
        let mut cuts = Vec::new();
        for c in &session.compactions {
            calls.extend(c.events.iter().filter_map(call));
            cuts.push(calls.len());
        }
        calls.extend(session.tail.iter().filter_map(call));
        for at in BEHIND..(calls.len() + 1).saturating_sub(AHEAD) {
            if !seen.insert(calls[at].uuid) {
                continue;
            }
            if cuts.contains(&at) {
                real.push(reopened(&calls, at));
            } else if cuts.iter().all(|c| c.abs_diff(at) > AHEAD) {
                ordinary.push(reopened(&calls, at));
            }
        }
    }
    Reopened {
        after_compaction: average(&real),
        ordinary: average(&ordinary),
    }
}

fn average(points: &[(usize, usize)]) -> Average {
    let n = points.len().max(1) as f64;
    Average {
        points: points.len(),
        files: points.iter().map(|p| p.0 as f64).sum::<f64>() / n,
        tokens: points.iter().map(|p| p.1 as f64).sum::<f64>() / n,
    }
}

/// Files already seen before `at` and opened again after it without a write in
/// between, and the size of the outputs that reopened them.
fn reopened(calls: &[Call], at: usize) -> (usize, usize) {
    let mut known: HashSet<&String> = HashSet::new();
    for c in &calls[at - BEHIND..at] {
        known.extend(&c.views);
        known.retain(|f| !c.writes.contains(*f));
    }
    let (mut files, mut tokens) = (HashSet::new(), 0);
    for c in &calls[at..at + AHEAD] {
        let before = files.len();
        files.extend(c.views.iter().filter(|f| known.contains(f)));
        if files.len() > before {
            tokens += c.tokens;
        }
        known.retain(|f| !c.writes.contains(*f));
    }
    (files.len(), tokens)
}

fn call(event: &Event) -> Option<Call<'_>> {
    let Event::Tool {
        uuid,
        name,
        input,
        tokens,
        ..
    } = event
    else {
        return None;
    };
    let path = || {
        input["file_path"]
            .as_str()
            .map(base_name)
            .into_iter()
            .collect::<HashSet<_>>()
    };
    let (views, writes) = match name.as_str() {
        "Read" => (path(), HashSet::new()),
        "Edit" | "Write" | "MultiEdit" => (HashSet::new(), path()),
        "Bash" => shell_files(input["command"].as_str().unwrap_or_default()),
        _ => Default::default(),
    };
    Some(Call {
        uuid,
        views,
        writes,
        tokens: *tokens,
    })
}

/// The same file is written as a relative and an absolute path, so names are compared.
fn base_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// Files a shell command looks at, and files it writes with `>`.
fn shell_files(command: &str) -> (HashSet<String>, HashSet<String>) {
    const VIEWERS: &[&str] = &[
        "cat", "sed", "head", "tail", "less", "grep", "rg", "awk", "wc",
    ];
    let command = without_heredocs(command).replace('>', " > ");
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || "\"'`;|&()<,=".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    let (mut views, mut writes) = (HashSet::new(), HashSet::new());
    let looks = words.iter().any(|w| VIEWERS.contains(w));
    for (i, word) in words.iter().enumerate() {
        if !is_file(word) {
            continue;
        }
        if i > 0 && words[i - 1] == ">" {
            writes.insert(base_name(word));
        } else if looks {
            views.insert(base_name(word));
        }
    }
    views.retain(|f| !writes.contains(f));
    (views, writes)
}

/// A known extension is required: `json.load` in an inline script is not a file.
fn is_file(word: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        "bib", "c", "cc", "cfg", "conf", "cpp", "cs", "css", "csv", "env", "ex", "go", "h", "hpp",
        "html", "ini", "java", "js", "json", "jsonl", "jsx", "kt", "lock", "log", "lua", "md",
        "mjs", "nix", "php", "py", "rb", "rs", "scala", "scss", "sh", "sql", "svelte", "swift",
        "tex", "toml", "ts", "tsx", "txt", "vue", "xml", "yaml", "yml", "zig",
    ];
    let name = base_name(word);
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && !stem.contains(['*', '$', '{']) && EXTENSIONS.contains(&ext)
    })
}

/// Drops the text between `<<EOF` and `EOF`: it is content, not a command.
fn without_heredocs(command: &str) -> String {
    let mut out = String::new();
    let mut end: Option<String> = None;
    for line in command.lines() {
        if let Some(marker) = &end {
            if line.trim() == marker {
                end = None;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if let Some((_, rest)) = line.split_once("<<")
            && !rest.starts_with('<')
        {
            let marker: String = rest
                .trim_start_matches(['-', ' ', '\'', '"', '\\'])
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            end = (!marker.is_empty()).then_some(marker);
        }
    }
    out
}

#[derive(Debug, Default, Serialize)]
pub struct Tally {
    pub kept: usize,
    pub unclear: usize,
    pub missing: usize,
}

#[derive(Debug, Serialize)]
pub struct Stats {
    pub version: &'static str,
    pub sessions: usize,
    pub compactions: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
    pub details: Vec<(&'static str, Tally)>,
    pub reopened: Reopened,
}

/// Counts only: nothing in here comes from the text of a conversation.
pub fn stats(sessions: &[Session]) -> Stats {
    use crate::analyze::{Kind, Status, analyze};
    let mut tallies: HashMap<Kind, Tally> = HashMap::new();
    let mut seen = HashSet::new();
    let (mut used, mut before, mut after) = (0, 0, 0);
    for session in sessions {
        let mut counted = false;
        for c in &session.compactions {
            if !seen.insert((&c.timestamp, c.pre_tokens)) {
                continue;
            }
            counted = true;
            before += c.pre_tokens;
            after += c.post_tokens;
            for item in analyze(c).items {
                let t = tallies.entry(item.kind).or_default();
                match item.status {
                    Status::Kept => t.kept += 1,
                    Status::Unclear => t.unclear += 1,
                    Status::Missing => t.missing += 1,
                }
            }
        }
        used += usize::from(counted);
    }
    let n = seen.len().max(1) as u64;
    Stats {
        version: env!("CARGO_PKG_VERSION"),
        sessions: used,
        compactions: seen.len(),
        tokens_before: before / n,
        tokens_after: after / n,
        details: Kind::ALL
            .into_iter()
            .filter_map(|k| Some((k.heading(), tallies.remove(&k)?)))
            .collect(),
        reopened: measure(sessions),
    }
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "{} compactions in {} sessions, {} → {} tokens on average\n",
            self.compactions,
            self.sessions,
            crate::tokens(self.tokens_before),
            crate::tokens(self.tokens_after)
        )?;
        writeln!(
            f,
            "{:<24}{:>6}{:>9}{:>9}",
            "In the summary", "kept", "unclear", "missing"
        )?;
        for (name, t) in &self.details {
            writeln!(f, "{name:<24}{:>6}{:>9}{:>9}", t.kept, t.unclear, t.missing)?;
        }
        let (a, o) = (&self.reopened.after_compaction, &self.reopened.ordinary);
        if a.points == 0 || o.points == 0 {
            return writeln!(
                f,
                "\nNot enough tool calls around a compaction to compare reopened files."
            );
        }
        writeln!(
            f,
            "\nNext {AHEAD} tool calls          after compacting   ordinary point"
        )?;
        writeln!(
            f,
            "{:<24}{:>20.1}{:>17.1}",
            "Seen files reopened", a.files, o.files
        )?;
        writeln!(
            f,
            "{:<24}{:>20.0}{:>17.0}",
            "Tokens spent on that", a.tokens, o.tokens
        )?;
        if a.points < 10 {
            writeln!(
                f,
                "Only {} compactions could be compared, so read this loosely.",
                a.points
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(s: &HashSet<String>) -> Vec<&str> {
        let mut v: Vec<&str> = s.iter().map(String::as_str).collect();
        v.sort();
        v
    }

    #[test]
    fn reads_shell_commands() {
        let (v, w) = shell_files("cd x && cat src/a.rs | head -5 > out/b.txt; grep foo \"c.py\"");
        assert_eq!(names(&v), ["a.rs", "c.py"]);
        assert_eq!(names(&w), ["b.txt"]);
        let (v, _) = shell_files("cat a.md; python -c 'json.load(x)'");
        assert_eq!(names(&v), ["a.md"]);
        let (v, _) = shell_files("python run.py");
        assert!(v.is_empty());
        let (v, w) = shell_files("cat > a.py <<'EOF'\nopen('hidden.json')\nEOF\ncat b.md");
        assert_eq!((names(&v), names(&w)), (vec!["b.md"], vec!["a.py"]));
    }

    #[test]
    fn a_file_written_since_is_not_reopened() {
        let view = |f: &str| Call {
            uuid: "",
            views: HashSet::from([f.to_string()]),
            writes: HashSet::new(),
            tokens: 10,
        };
        let mut calls: Vec<Call> = (0..BEHIND).map(|_| view("a.rs")).collect();
        calls.push(Call {
            writes: HashSet::from(["b.rs".to_string()]),
            ..view("b.rs")
        });
        calls.extend((0..AHEAD).map(|i| view(if i % 2 == 0 { "a.rs" } else { "b.rs" })));
        // b.rs changed just before the point, so only a.rs counts, and only once.
        assert_eq!(reopened(&calls, BEHIND + 1), (1, 10));
    }

    #[test]
    fn stats_hold_no_conversation_text() {
        let s = serde_json::to_string(&stats(&[crate::demo()])).unwrap();
        for private in ["shop", "refund", "Marta", "demo"] {
            assert!(!s.contains(private), "{private} in {s}");
        }
    }
}
