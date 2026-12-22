//! Decides which earlier details are still present after a compaction.
//!
//! Each detail is compared with every passage of the summary. Rare words count
//! for more than common ones, and the best passage is kept as evidence so the
//! reader can overrule the verdict.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::log::{Compaction, Event};

const KEPT: f64 = 0.60;
const KEPT_SHORT: f64 = 0.80;
const UNCLEAR: f64 = 0.35;
/// Longer messages are mostly pasted text rather than instructions.
const PASTE_CHARS: usize = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Missing,
    /// Some of it is there. Comparing words cannot settle these.
    Unclear,
    Kept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Rule,
    Decision,
    Request,
    File,
    Failure,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Rule,
        Kind::Decision,
        Kind::Request,
        Kind::File,
        Kind::Failure,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Rule => "rule",
            Kind::Decision => "decision",
            Kind::Request => "request",
            Kind::File => "file",
            Kind::Failure => "failure",
        }
    }

    pub fn heading(self) -> &'static str {
        match self {
            Kind::Rule => "Rules you gave",
            Kind::Decision => "Decisions you made",
            Kind::Request => "Things you asked for",
            Kind::File => "Files changed",
            Kind::Failure => "Failed attempts",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub kind: Kind,
    pub status: Status,
    pub text: String,
    /// The closest passage in the summary, or why the item counts as kept.
    pub evidence: String,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub pre_tokens: u64,
    pub post_tokens: u64,
    pub items: Vec<Item>,
}

impl Report {
    pub fn count(&self, status: Status) -> usize {
        self.items.iter().filter(|i| i.status == status).count()
    }
}

pub fn analyze(c: &Compaction) -> Report {
    let mut drafts = collect(&c.events);
    let mut seen = HashSet::new();
    drafts.retain(|d| seen.insert((d.kind, d.text.to_lowercase())));

    let matcher = Matcher::new(&c.summary, &drafts);
    let mut items: Vec<Item> = drafts
        .into_iter()
        .map(|d| {
            let (status, evidence, score) = if c.preserved.contains(&d.uuid) {
                (Status::Kept, "Carried over word for word.".into(), 1.0)
            } else if d.kind == Kind::File {
                judge_file(&d.text, c)
            } else {
                matcher.judge(&d)
            };
            Item {
                kind: d.kind,
                status,
                text: d.text,
                evidence,
                score,
            }
        })
        .collect();
    items.sort_by_key(|i| (i.status, i.kind));
    Report {
        pre_tokens: c.pre_tokens,
        post_tokens: c.post_tokens,
        items,
    }
}

/// A note to paste back into the session.
pub fn restore_note<'a>(items: impl IntoIterator<Item = &'a Item>) -> String {
    let items: Vec<_> = items.into_iter().collect();
    if items.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "The conversation was compacted and these earlier details may be missing from your \
         summary. They still apply unless I have changed them since.\n",
    );
    for kind in Kind::ALL {
        let mut group = items.iter().filter(|i| i.kind == kind).peekable();
        if group.peek().is_none() {
            continue;
        }
        out.push_str(&format!("\n{}:\n", kind.heading()));
        for item in group {
            out.push_str(&format!("- {}\n", item.text.replace('\n', "\n  ")));
        }
    }
    out
}

struct Draft {
    uuid: String,
    kind: Kind,
    text: String,
}

fn collect(events: &[Event]) -> Vec<Draft> {
    let mut out = Vec::new();
    for (i, event) in events.iter().enumerate() {
        let uuid = event.uuid().to_string();
        match event {
            Event::Human { text, .. } => split_message(&uuid, text, &mut out),
            Event::Answer {
                question, answer, ..
            } => out.push(Draft {
                uuid,
                kind: Kind::Decision,
                text: clean(&format!(
                    "{question} → {}",
                    answer.replace("(Recommended)", "")
                )),
            }),
            Event::Tool {
                name,
                input,
                output,
                failed,
                ..
            } => {
                if *failed {
                    if let Some(text) = failure(name, input, output)
                        && !retried_ok(&events[i + 1..], name, input)
                    {
                        out.push(Draft {
                            uuid,
                            kind: Kind::Failure,
                            text,
                        });
                    }
                } else if matches!(
                    name.as_str(),
                    "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
                ) && let Some(path) = input["file_path"]
                    .as_str()
                    .or(input["notebook_path"].as_str())
                    && !path.starts_with("/tmp/")
                {
                    out.push(Draft {
                        uuid,
                        kind: Kind::File,
                        text: clean(path),
                    });
                }
            }
        }
    }
    out
}

/// Pulls standing rules out of a message; what is left is one request.
fn split_message(uuid: &str, text: &str, out: &mut Vec<Draft>) {
    let mut rest = Vec::new();
    for sentence in sentences(text) {
        let words = tokens(&sentence);
        if is_rule(&sentence) && words.len() >= 2 && sentence.chars().count() < 400 {
            out.push(Draft {
                uuid: uuid.to_string(),
                kind: Kind::Rule,
                text: sentence,
            });
        } else {
            rest.push(sentence);
        }
    }
    if text.chars().count() > PASTE_CHARS {
        rest.truncate(2);
    }
    let rest = rest.join(" ");
    if tokens(&rest).len() >= 3 {
        out.push(Draft {
            uuid: uuid.to_string(),
            kind: Kind::Request,
            text: rest,
        });
    }
}

fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut current = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            current.push(c);
            // "main.rs" and "v1.2" are not sentence ends.
            if matches!(c, '.' | '!' | '?' | ';') && chars.peek().is_none_or(|n| n.is_whitespace())
            {
                out.push(std::mem::take(&mut current));
            }
        }
        out.push(current);
    }
    out.iter()
        .map(|s| clean(s.trim().trim_start_matches(['-', '*', '•', '#', ' '])))
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_rule(sentence: &str) -> bool {
    const WORDS: &[&str] = &[
        "never",
        "always",
        "must",
        "dont",
        "cannot",
        "only",
        "avoid",
        "ensure",
        "shouldnt",
        "mustnt",
        "forbidden",
        "nunca",
        "siempre",
        "mai",
        "sempre",
    ];
    const PHRASES: &[&str] = &[
        "do not",
        "make sure",
        "instead of",
        "should not",
        "from now on",
        "no longer",
        "not allowed",
        "has to be",
        "have to be",
    ];
    if sentence.trim_end().ends_with('?') {
        return false;
    }
    let s = normalize(sentence);
    s.split_whitespace().any(|w| WORDS.contains(&w))
        || PHRASES
            .iter()
            .any(|p| format!(" {s} ").contains(&format!(" {p} ")))
}

fn is_negative(s: &str) -> bool {
    const WORDS: &[&str] = &[
        "never",
        "dont",
        "not",
        "no",
        "avoid",
        "cannot",
        "cant",
        "without",
        "mustnt",
        "shouldnt",
        "forbidden",
        "nunca",
        "mai",
        "none",
        "untouched",
        "only",
        "excluded",
        "prohibited",
        "refuse",
        "off",
        "forbids",
        "instead",
    ];
    normalize(s).split_whitespace().any(|w| WORDS.contains(&w))
}

fn failure(name: &str, input: &serde_json::Value, output: &str) -> Option<String> {
    // Refused calls say nothing about the work itself.
    const NOT_ATTEMPTS: &[&str] = &[
        "<tool_use_error>",
        "The user doesn't want to proceed",
        "Permission for this action",
        "Permission to use",
        "auto mode classifier",
        "[Request interrupted",
    ];
    if name != "Bash" || NOT_ATTEMPTS.iter().any(|p| output.contains(p)) {
        return None;
    }
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Exit code"))
        .collect();
    // `grep` finding nothing also exits with 1. Require something that reads like an error.
    let error = lines.iter().rev().find(|l| {
        let l = l.to_lowercase();
        [
            "error",
            "failed",
            "cannot",
            "not found",
            "denied",
            "panicked",
            "fatal",
            "no such",
        ]
        .iter()
        .any(|w| l.contains(w))
    })?;
    let what = input["description"]
        .as_str()
        .or_else(|| input["command"].as_str().and_then(|c| c.lines().next()))
        .unwrap_or("command");
    Some(format!(
        "{} → {}",
        clip(&clean(what), 120),
        clip(&clean(error), 200)
    ))
}

/// Whether the same program was later run successfully.
fn retried_ok(later: &[Event], name: &str, input: &serde_json::Value) -> bool {
    let key = command_key(input);
    !key.is_empty()
        && later.iter().any(|e| {
            matches!(e, Event::Tool { name: n, input: i, failed: false, .. }
                if n == name && command_key(i) == key)
        })
}

fn command_key(input: &serde_json::Value) -> String {
    let command = input["command"].as_str().unwrap_or_default();
    let command = match command.split_once("&&") {
        Some((cd, rest)) if cd.trim_start().starts_with("cd ") => rest,
        _ => command,
    };
    command
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
}

fn judge_file(path: &str, c: &Compaction) -> (Status, String, f64) {
    if c.reattached.contains(path) {
        return (
            Status::Kept,
            "Claude Code attached this file again after compacting.".into(),
            1.0,
        );
    }
    let mut parts = path.rsplit(['/', '\\']);
    let name = parts.next().unwrap_or(path);
    let parent = parts.next().unwrap_or_default();
    let line_with = |needle: &str| {
        c.summary
            .lines()
            .find(|l| mentions(l, needle))
            .map(|l| clean(l.trim()))
    };
    if let Some(line) = line_with(&format!("{parent}/{name}")) {
        return (Status::Kept, line, 1.0);
    }
    match line_with(name) {
        // Every project has several of these, so the name alone is ambiguous.
        Some(line) if is_generic(name) => (Status::Unclear, line, 0.5),
        Some(line) => (Status::Kept, line, 1.0),
        None => (Status::Missing, String::new(), 0.0),
    }
}

fn is_generic(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    [
        "mod", "lib", "main", "index", "__init__", "README", "utils", "types", "page", "route",
    ]
    .contains(&stem)
}

/// Like `contains`, but `main.rs` does not match inside `domain.rs`.
fn mentions(haystack: &str, needle: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    haystack.match_indices(needle).any(|(i, m)| {
        !haystack[..i].chars().next_back().is_some_and(word)
            && !haystack[i + m.len()..].chars().next().is_some_and(word)
    })
}

/// "3. Files" is about files. Its number must not match a "3" someone asked for.
fn without_number(line: &str) -> &str {
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    match rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
        Some(text) if rest.len() < line.len() => text,
        _ => line,
    }
}

struct Matcher {
    passages: Vec<(String, HashSet<String>)>,
    everything: HashSet<String>,
    weights: HashMap<String, f64>,
}

impl Matcher {
    fn new(summary: &str, drafts: &[Draft]) -> Self {
        let lines: Vec<String> = summary
            .lines()
            .map(|l| clean(without_number(l.trim())))
            .filter(|l| !l.is_empty())
            .collect();
        // Long lines hold several points, so compare with their sentences too.
        let mut passages: Vec<String> = lines.clone();
        for line in lines.iter().filter(|l| l.chars().count() > 300) {
            passages.extend(sentences(line));
        }
        passages.extend(lines.windows(2).map(|w| w.join(" ")));
        let passages: Vec<_> = passages
            .into_iter()
            .map(|p| {
                let t = tokens(&p).into_iter().collect::<HashSet<_>>();
                (p, t)
            })
            .collect();

        let mut df: HashMap<String, usize> = HashMap::new();
        let docs: Vec<HashSet<String>> = lines
            .iter()
            .map(String::as_str)
            .chain(drafts.iter().map(|d| d.text.as_str()))
            .map(|t| tokens(t).into_iter().collect())
            .collect();
        for word in docs.iter().flatten() {
            *df.entry(word.clone()).or_default() += 1;
        }
        let n = docs.len() as f64;
        let weights = df
            .into_iter()
            .map(|(word, count)| {
                let rare = ((n + 1.0) / (count as f64 + 1.0)).ln() + 1.0;
                let exact = word.chars().any(|c| c.is_ascii_digit());
                (word, if exact { rare * 1.5 } else { rare })
            })
            .collect();
        let everything = passages.iter().flat_map(|(_, t)| t.clone()).collect();
        Self {
            passages,
            everything,
            weights,
        }
    }

    fn coverage(&self, words: &HashSet<String>, target: &HashSet<String>) -> f64 {
        let weight = |w: &String| self.weights.get(w).copied().unwrap_or(1.0);
        let total: f64 = words.iter().map(weight).sum();
        if total == 0.0 {
            return 0.0;
        }
        words
            .iter()
            .filter(|w| target.contains(*w))
            .map(weight)
            .sum::<f64>()
            / total
    }

    fn judge(&self, d: &Draft) -> (Status, String, f64) {
        let words: HashSet<String> = tokens(&d.text).into_iter().collect();
        // The question is context; the answer is what must survive.
        let answer: Option<HashSet<String>> = (d.kind == Kind::Decision)
            .then(|| d.text.rsplit_once('→'))
            .flatten()
            .map(|(_, a)| tokens(a).into_iter().collect())
            .filter(|a: &HashSet<String>| !a.is_empty());
        let mut best = (0.0, "");
        for (passage, target) in &self.passages {
            let mut score = self.coverage(&words, target);
            if let Some(answer) = &answer {
                score = 0.3 * score + 0.7 * self.coverage(answer, target);
            }
            // On a tie the shorter passage is the better evidence.
            if score > best.0 || (score == best.0 && score > 0.0 && passage.len() < best.1.len()) {
                best = (score, passage);
            }
        }
        // A long message may be summarised across several places.
        let spread = self.coverage(&words, &self.everything) * 0.75;
        let score = if words.len() > 12 && answer.is_none() {
            f64::max(best.0, spread)
        } else {
            best.0
        };
        // A few common words match almost any summary, so short messages need more.
        let kept = if words.len() <= 5 { KEPT_SHORT } else { KEPT };
        let mut status = if score >= kept {
            Status::Kept
        } else if score >= UNCLEAR {
            Status::Unclear
        } else {
            Status::Missing
        };
        // "Never touch X" summarised as "touch X" has lost the point.
        if d.kind == Kind::Rule
            && status == Status::Kept
            && is_negative(&d.text)
            && !is_negative(best.1)
        {
            status = Status::Unclear;
        }
        let evidence = if best.0 >= 0.15 {
            best.1.to_string()
        } else {
            String::new()
        };
        (status, evidence, score)
    }
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\'' | '’'))
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .to_lowercase()
}

/// Meaningful words, lightly stemmed.
pub fn tokens(s: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "anywhere",
        "everywhere",
        "ever",
        "use",
        "using",
        "used",
        "every",
        "the",
        "and",
        "for",
        "you",
        "that",
        "this",
        "with",
        "are",
        "was",
        "but",
        "have",
        "has",
        "had",
        "can",
        "will",
        "would",
        "could",
        "should",
        "from",
        "they",
        "them",
        "then",
        "than",
        "what",
        "when",
        "where",
        "which",
        "who",
        "how",
        "why",
        "all",
        "any",
        "its",
        "it",
        "is",
        "in",
        "on",
        "of",
        "to",
        "a",
        "an",
        "or",
        "as",
        "at",
        "be",
        "by",
        "do",
        "does",
        "did",
        "if",
        "so",
        "we",
        "me",
        "my",
        "i",
        "im",
        "ill",
        "ive",
        "u",
        "ur",
        "your",
        "our",
        "us",
        "not",
        "no",
        "dont",
        "just",
        "also",
        "please",
        "okay",
        "ok",
        "yes",
        "now",
        "right",
        "there",
        "here",
        "some",
        "more",
        "very",
        "like",
        "want",
        "need",
        "lets",
        "let",
        "get",
        "got",
        "make",
        "sure",
        "must",
        "never",
        "always",
        "only",
        "too",
        "about",
        "into",
        "out",
        "up",
        "s",
        "t",
        "thats",
        "one",
        "user",
        "said",
        "asked",
    ];
    normalize(s)
        .split_whitespace()
        .filter(|w| !STOP.contains(w))
        .filter(|w| w.chars().count() > 1 || w.chars().all(|c| c.is_ascii_digit()))
        .map(stem)
        .collect()
}

pub fn stem(w: &str) -> String {
    let mut s = w;
    if w.is_ascii() {
        for suffix in ["ing", "ed", "es", "s", "ly"] {
            if let Some(cut) = s.strip_suffix(suffix)
                && cut.len() >= 3
                && !cut.ends_with('s')
            {
                s = cut;
                break;
            }
        }
        if s.len() > 3 {
            s = s.strip_suffix('e').unwrap_or(s);
        }
    }
    s.to_string()
}

/// One line, without control characters that could drive the terminal.
pub fn clean(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn human(text: &str) -> Event {
        Event::Human {
            uuid: text.into(),
            text: text.into(),
        }
    }

    fn tool(command: &str, output: &str, failed: bool) -> Event {
        Event::Tool {
            uuid: command.into(),
            name: "Bash".into(),
            input: json!({ "command": command }),
            output: output.into(),
            tokens: 0,
            failed,
        }
    }

    fn run(summary: &str, events: Vec<Event>) -> Report {
        analyze(&Compaction {
            summary: summary.into(),
            events,
            ..Default::default()
        })
    }

    #[test]
    fn finds_kept_and_missing_rules() {
        let r = run(
            "1. Intent\n- Never modify the db/migrations folder\n- Build the invoice page",
            vec![
                human("Never modify the db/migrations folder."),
                human("Always use tabs in Makefiles."),
            ],
        );
        assert_eq!(r.items[0].status, Status::Missing);
        assert!(r.items[0].text.contains("Makefiles"));
        assert_eq!(r.items[1].status, Status::Kept);
    }

    #[test]
    fn a_rule_that_lost_its_negation_is_not_kept() {
        let r = run(
            "- Modify the billing schema",
            vec![human("Never modify the billing schema.")],
        );
        assert_eq!(r.items[0].status, Status::Unclear);
    }

    #[test]
    fn list_numbers_are_not_answers() {
        assert_eq!(without_number("3. Files"), "Files");
        assert_eq!(without_number("3.5 seconds"), "3.5 seconds");
        assert_eq!(without_number(". odd"), ". odd");
        let answer = Event::Answer {
            uuid: "a".into(),
            question: "Should partial refunds be allowed?".into(),
            answer: "Yes, up to 3 per order".into(),
        };
        let summary = "1. Intent\n- Refunds API\n3. Files:\n- handler.py: POST /orders/refunds";
        assert_ne!(run(summary, vec![answer]).items[0].status, Status::Kept);
    }

    #[test]
    fn questions_are_not_rules() {
        assert!(!is_rule("must it be relative?"));
        assert!(is_rule("Don’t push to main."));
    }

    #[test]
    fn preserved_messages_are_kept() {
        let mut c = Compaction {
            summary: "nothing relevant".into(),
            events: vec![human("Always use tabs in Makefiles")],
            ..Default::default()
        };
        c.preserved.insert("Always use tabs in Makefiles".into());
        assert_eq!(analyze(&c).items[0].status, Status::Kept);
    }

    #[test]
    fn file_names_match_whole_names_only() {
        assert!(mentions("edited `main.rs`.", "main.rs"));
        assert!(!mentions("edited domain.rs", "main.rs"));
    }

    #[test]
    fn fixed_failures_are_dropped() {
        let bad = "error: test refunds failed";
        let r = run(
            "x",
            vec![
                tool("cargo test refunds", bad, true),
                tool("cargo test refunds", "ok", false),
            ],
        );
        assert!(r.items.is_empty());
        let r = run("x", vec![tool("cargo test refunds", bad, true)]);
        assert_eq!(r.items.len(), 1);
        let r = run("x", vec![tool("grep foo", "Exit code 1", true)]);
        assert!(r.items.is_empty());
    }

    #[test]
    fn output_cannot_carry_escape_codes() {
        assert!(!clean("a\u{1b}[31mred\u{7}").contains(['\u{1b}', '\u{7}']));
    }

    #[test]
    fn note_groups_items_and_is_empty_without_them() {
        assert_eq!(restore_note(&[]), "");
        let r = run("x", vec![human("Always use tabs in Makefiles")]);
        let note = restore_note(&r.items);
        assert!(note.contains("Rules you gave:\n- Always use tabs"));
    }

    /// Hand-written pairs. Rewording must not be reported as missing.
    #[test]
    fn rewording_is_not_missing() {
        for (said, summary) in [
            (
                "Don't use floats for money anywhere.",
                "- Amounts are stored as integer cents, not floats.",
            ),
            (
                "Never push directly to main.",
                "- User forbids pushing to main; open a PR",
            ),
            (
                "Always run the linter before committing.",
                "- Linter must pass before each commit",
            ),
            (
                "Make sure the API key is not logged.",
                "- API keys must never be logged",
            ),
            (
                "Only support Python 3.12 and newer.",
                "- Requires Python 3.12+",
            ),
            (
                "Avoid adding new dependencies.",
                "- No new dependencies allowed",
            ),
            (
                "The export must finish in under 2 seconds.",
                "- Performance target: export under 2 s",
            ),
        ] {
            let r = run(
                &format!("1. Constraints\n{summary}\n- Other work on the parser"),
                vec![human(said)],
            );
            assert_ne!(r.items[0].status, Status::Missing, "{said}");
        }
    }

    /// A known limit, kept here so an improvement shows up as a failing test.
    #[test]
    fn synonyms_are_reported_as_missing() {
        let r = run(
            "1. Constraints\n- legacy/ is off limits\n- Other work on the parser",
            vec![human("Do not touch the legacy folder.")],
        );
        assert_eq!(r.items[0].status, Status::Missing);
    }

    #[test]
    fn unrelated_text_is_not_kept() {
        let summary = "1. Intent\n- Build the invoice page\n- src/invoice.rs: renders totals\n- Fix the date bug";
        for said in [
            "Don't use floats for money anywhere.",
            "Always run the linter before committing.",
            "Only support Python 3.12 and newer.",
            "Do not touch the legacy folder.",
        ] {
            assert_eq!(
                run(summary, vec![human(said)]).items[0].status,
                Status::Missing,
                "{said}"
            );
        }
    }

    /// Run on your own logs: `cargo test --release unrelated_sessions -- --ignored --nocapture`.
    /// Details from one project are checked against summaries of another, so "kept" is wrong.
    #[test]
    #[ignore = "reads your real logs"]
    fn unrelated_sessions() {
        let sessions = crate::log::load_all(&crate::log::projects_dir().unwrap()).unwrap();
        let mut counts: HashMap<(Kind, Status), usize> = HashMap::new();
        for a in &sessions {
            for b in sessions.iter().filter(|b| b.project != a.project) {
                for (x, y) in a
                    .compactions
                    .iter()
                    .flat_map(|x| b.compactions.iter().map(move |y| (x, y)))
                {
                    let mixed = Compaction {
                        summary: y.summary.clone(),
                        events: x.events.clone(),
                        ..Default::default()
                    };
                    for i in analyze(&mixed).items {
                        *counts.entry((i.kind, i.status)).or_default() += 1;
                    }
                }
            }
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        counts.sort();
        for ((kind, status), n) in counts {
            println!("{:<9} {status:?}: {n}", kind.label());
        }
    }
}
