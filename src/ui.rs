//! The interactive interface.
//!
//! Only the terminal's own colours are used, so it follows light and dark themes.

use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Flex, Layout, Margin, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph,
};

use crate::analyze::{
    Item, Kind, Report, Status, analyze, clean, clip, restore_note, stem, tokens,
};
use crate::log::Session;
use crate::stats::{AHEAD, Stats, stats};
use crate::{ago, tokens as short};

const DIM: Color = Color::DarkGray;
const ACCENT: Color = Color::Cyan;
const STATUSES: [Status; 3] = [Status::Missing, Status::Unclear, Status::Kept];

pub fn run(sessions: Vec<Session>) -> Result<()> {
    let mut app = App::new(sessions);
    let mut terminal = ratatui::try_init()?;
    let result = (|| -> Result<()> {
        while !app.quit {
            terminal.draw(|f| app.draw(f))?;
            if let Event::Key(key) = event::read()?
                && key.kind != KeyEventKind::Release
            {
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    break;
                }
                app.key(key.code);
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}

struct App {
    sessions: Vec<Session>,
    /// One report per compaction, for every session.
    reports: Vec<Vec<Report>>,
    cursor: usize,
    scroll: ListState,
    open: Option<Detail>,
    stats: Option<Stats>,
    help: bool,
    quit: bool,
}

/// One open session.
struct Detail {
    session: usize,
    compaction: usize,
    cursor: usize,
    scroll: ListState,
    show_all: bool,
    picked: HashSet<usize>,
    message: String,
}

impl App {
    fn new(sessions: Vec<Session>) -> Self {
        let reports = sessions
            .iter()
            .map(|s| s.compactions.iter().map(analyze).collect())
            .collect();
        let mut app = Self {
            sessions,
            reports,
            cursor: 0,
            scroll: ListState::default(),
            open: None,
            stats: None,
            help: false,
            quit: false,
        };
        // With a single session there is nothing to choose.
        if app.sessions.len() == 1 {
            app.open_selected();
        }
        app
    }

    fn open_selected(&mut self) {
        let Some(reports) = self.reports.get(self.cursor).filter(|r| !r.is_empty()) else {
            return;
        };
        self.open = Some(Detail {
            session: self.cursor,
            compaction: reports.len() - 1,
            cursor: 0,
            scroll: ListState::default(),
            show_all: false,
            picked: HashSet::new(),
            message: String::new(),
        });
    }

    fn key(&mut self, key: KeyCode) {
        if key == KeyCode::Char('q') {
            self.quit = true;
            return;
        }
        // Help and stats sit on top, so they close first.
        if self.help {
            self.help = false;
            return;
        }
        if key == KeyCode::Char('?') {
            self.help = true;
            return;
        }
        if self.stats.is_some() {
            if matches!(key, KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('s')) {
                self.stats = None;
            }
            return;
        }
        if key == KeyCode::Char('s') {
            self.stats = Some(stats(&self.sessions));
            return;
        }
        let Some(d) = &mut self.open else {
            match key {
                KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.cursor = (self.cursor + 1).min(self.sessions.len().saturating_sub(1));
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open_selected(),
                KeyCode::Esc => self.quit = true,
                _ => {}
            }
            return;
        };
        let reports = &self.reports[d.session];
        let report = &reports[d.compaction];
        d.message.clear();
        match key {
            KeyCode::Esc | KeyCode::Backspace => {
                if self.sessions.len() > 1 {
                    self.open = None;
                } else {
                    self.quit = true;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => d.cursor = d.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                d.cursor = (d.cursor + 1).min(d.visible(report).len().saturating_sub(1));
            }
            KeyCode::Left | KeyCode::Char('h') => d.go_to(d.compaction.saturating_sub(1)),
            KeyCode::Right | KeyCode::Char('l') => {
                d.go_to((d.compaction + 1).min(reports.len() - 1));
            }
            KeyCode::Char('a') => {
                d.show_all = !d.show_all;
                d.cursor = 0;
            }
            KeyCode::Char(' ') => {
                if let Some(i) = d.selected(report)
                    && !d.picked.remove(&i)
                {
                    d.picked.insert(i);
                }
            }
            KeyCode::Char('c') => d.copy(report),
            _ => {}
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        // Give the text room to breathe, unless there is none to give.
        let area = if area.width >= 60 && area.height >= 16 {
            area.inner(Margin::new(2, 1))
        } else {
            area
        };
        if let Some(stats) = &self.stats {
            draw_stats(f, area, stats);
        } else if let Some(d) = &mut self.open {
            d.draw(f, area, &self.sessions[d.session], &self.reports[d.session]);
        } else {
            self.draw_sessions(f, area);
        }
        if self.help {
            draw_help(f);
        }
    }

    fn draw_sessions(&mut self, f: &mut Frame, area: Rect) {
        let [head, columns, body, foot] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(area);
        let compactions: usize = self.reports.iter().map(Vec::len).sum();
        header(
            f,
            head,
            vec!["Did Claude really forget?".into()],
            format!(
                "{} · {}",
                plural(self.sessions.len(), "session"),
                plural(compactions, "compaction")
            ),
        );

        // The title gives way first when the window is narrow.
        let width = body.width as usize;
        let project = if width >= 100 { 26 } else { 16 };
        let bar = if width >= 100 { 16 } else { 8 };
        let title = width.saturating_sub(2 + project + 6 + 12 + bar + 7);
        f.render_widget(
            Line::from(format!(
                "  {:<project$}{:<title$}{:>5} {:>11}  {}",
                "PROJECT", "SESSION", "AGE", "COMPACTIONS", "KEPT"
            ))
            .fg(DIM),
            columns,
        );
        let rows = self.sessions.iter().zip(&self.reports).enumerate();
        let rows = rows.map(|(i, (s, reports))| {
            let selected = i == self.cursor;
            let name = if s.title.is_empty() { &s.id } else { &s.title };
            let counts = STATUSES.map(|st| reports.iter().map(|r| r.count(st)).sum::<usize>());
            let total: usize = counts.iter().sum();
            let mut line = vec![
                pointer(selected),
                format!("{:<project$}", clip(&clean(&s.project), project - 2)).fg(ACCENT),
                strong(
                    format!("{:<title$}", clip(&clean(name), title.saturating_sub(2))),
                    selected,
                ),
                format!("{:>5} {:>11}  ", ago(s.modified), reports.len()).fg(DIM),
            ];
            line.extend(stacked(counts, bar));
            if let Some(percent) = (counts[2] * 100).checked_div(total) {
                line.push(format!(" {percent:>3}%").into());
            }
            ListItem::new(Line::from(line))
        });
        self.scroll.select(Some(self.cursor));
        f.render_stateful_widget(List::new(rows), body, &mut self.scroll);
        footer(
            f,
            foot,
            &[
                ("↑↓", "move"),
                ("enter", "open"),
                ("s", "stats"),
                ("?", "help"),
                ("q", "quit"),
            ],
            "",
        );
    }
}

impl Detail {
    /// The items on screen, grouped by kind with the worst first.
    fn visible(&self, r: &Report) -> Vec<usize> {
        let mut shown: Vec<usize> = (0..r.items.len())
            .filter(|&i| self.show_all || r.items[i].status != Status::Kept)
            .collect();
        shown.sort_by_key(|&i| (r.items[i].kind, r.items[i].status));
        shown
    }

    fn selected(&self, r: &Report) -> Option<usize> {
        self.visible(r).get(self.cursor).copied()
    }

    fn go_to(&mut self, compaction: usize) {
        if compaction != self.compaction {
            self.compaction = compaction;
            self.picked.clear();
            self.cursor = 0;
        }
    }

    fn copy(&mut self, r: &Report) {
        let items: Vec<&Item> = r
            .items
            .iter()
            .enumerate()
            .filter(|(i, item)| {
                if self.picked.is_empty() {
                    item.status == Status::Missing
                } else {
                    self.picked.contains(i)
                }
            })
            .map(|(_, item)| item)
            .collect();
        self.message = if items.is_empty() {
            "Nothing is missing. Pick items with space to copy them.".into()
        } else {
            match copy_to_clipboard(&restore_note(items.iter().copied())) {
                Ok(()) => format!(
                    "✓ Copied {}. Paste into Claude to bring them back.",
                    plural(items.len(), "detail")
                ),
                Err(e) => format!("Could not copy: {e}"),
            }
        };
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, session: &Session, reports: &[Report]) {
        let r = &reports[self.compaction];
        let roomy = area.height >= 18;
        let [head, context, body, foot] = Layout::vertical([
            Constraint::Length(if roomy { 2 } else { 1 }),
            Constraint::Length(if roomy { 5 } else { 3 }),
            Constraint::Min(1),
            Constraint::Length(if roomy { 2 } else { 1 }),
        ])
        .areas(area);

        let c = &session.compactions[self.compaction];
        let name = if session.title.is_empty() {
            &session.id
        } else {
            &session.title
        };
        let when = c.timestamp.get(..16).unwrap_or_default().replace('T', " ");
        header(
            f,
            head,
            vec![
                clean(&session.project).fg(ACCENT),
                " › ".fg(DIM),
                clean(name).into(),
            ],
            format!(
                "{} · {when} UTC",
                if c.auto { "automatic" } else { "manual" }
            ),
        );
        self.draw_context(f, context, reports, roomy);

        // Side by side when there is room, stacked otherwise.
        let (list, compare, divider) = if body.width >= 90 {
            let [list, compare] =
                Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .areas(body);
            (list, compare, Borders::LEFT)
        } else {
            let [list, compare] =
                Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)])
                    .areas(body);
            (list, compare, Borders::TOP)
        };
        self.draw_items(f, list, r);
        let block = Block::new()
            .borders(divider)
            .border_style(Style::new().fg(DIM))
            .padding(Padding::left(if divider == Borders::LEFT { 2 } else { 0 }));
        let inner = block.inner(compare);
        f.render_widget(block, compare);
        if let Some(i) = self.selected(r) {
            draw_comparison(f, inner, &r.items[i]);
        }

        let copy = if self.picked.is_empty() {
            "copy missing"
        } else {
            "copy picked"
        };
        let filter = if self.show_all {
            "hide kept"
        } else {
            "show kept"
        };
        let mut keys = vec![("↑↓", "move")];
        if reports.len() > 1 {
            keys.push(("←→", "compaction"));
        }
        keys.extend([
            ("space", "pick"),
            ("c", copy),
            ("a", filter),
            ("s", "stats"),
            ("?", "help"),
        ]);
        footer(f, foot, &keys, &self.message);
    }

    /// How much of the context survived, and what that did to the details.
    fn draw_context(&self, f: &mut Frame, area: Rect, reports: &[Report], roomy: bool) {
        let r = &reports[self.compaction];
        let width = area.width as usize;

        let mut tabs = vec!["Compaction ".fg(DIM)];
        // Keep the current one on screen in sessions with many compactions.
        let fit = (width.saturating_sub(16) / 5).max(1);
        let start = (self.compaction + 1).saturating_sub(fit);
        if start > 0 {
            tabs.push("‹".fg(DIM));
        }
        for i in (start..reports.len()).take(fit) {
            let label = format!(" {} ", i + 1);
            tabs.push(if i == self.compaction {
                label.fg(ACCENT).reversed().bold()
            } else {
                label.fg(DIM)
            });
        }
        if start + fit < reports.len() {
            tabs.push("›".fg(DIM));
        }

        let cleared =
            r.pre_tokens.saturating_sub(r.post_tokens) as f64 / r.pre_tokens.max(1) as f64 * 100.0;
        let label = format!(
            "  {} → {} tokens, {cleared:.0}% cleared",
            short(r.pre_tokens),
            short(r.post_tokens)
        );
        let bar = width.saturating_sub(label.chars().count());
        let left =
            (r.post_tokens as usize * bar / r.pre_tokens.max(1) as usize).clamp(1, bar.max(1));
        let context = Line::from(vec![
            "━".repeat(left.min(bar)).fg(ACCENT).bold(),
            "╌".repeat(bar.saturating_sub(left)).fg(DIM),
            label.into(),
        ]);

        let mut counts = Vec::new();
        for status in STATUSES {
            let (mark, name, color) = look(status);
            let n = r.count(status);
            let color = if n == 0 { DIM } else { color };
            counts.push(format!("{mark} {n}").fg(color).bold());
            counts.push(format!(" {name}    ").fg(DIM));
        }
        let lines = if roomy {
            vec![
                Line::from(tabs),
                context,
                Line::default(),
                Line::from(counts),
            ]
        } else {
            vec![Line::from(tabs), context, Line::from(counts)]
        };
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_items(&mut self, f: &mut Frame, area: Rect, r: &Report) {
        let visible = self.visible(r);
        if visible.is_empty() {
            let text = if r.items.is_empty() {
                vec![Line::from("There was nothing to compare here.")]
            } else {
                vec![
                    Line::from("Everything survived this one.".green().bold()),
                    Line::from("Press a to see what was kept.".fg(DIM)),
                ]
            };
            f.render_widget(Paragraph::new(text), area);
            return;
        }
        let width = (area.width as usize).saturating_sub(7);
        let mut rows = Vec::new();
        let mut selected_row = 0;
        let mut group = None;
        for (n, &i) in visible.iter().enumerate() {
            let item = &r.items[i];
            if group != Some(item.kind) {
                if group.is_some() {
                    rows.push(ListItem::new(""));
                }
                rows.push(ListItem::new(Line::from(
                    item.kind.heading().fg(DIM).bold(),
                )));
                group = Some(item.kind);
            }
            let selected = n == self.cursor;
            if selected {
                selected_row = rows.len();
            }
            let (mark, _, color) = look(item.status);
            // The end of a path says more than its beginning.
            let text = if item.kind == Kind::File {
                clip_start(&item.text, width)
            } else {
                clip(&item.text, width)
            };
            rows.push(ListItem::new(Line::from(vec![
                pointer(selected),
                format!("{mark} ").fg(color).bold(),
                if self.picked.contains(&i) {
                    "● ".fg(ACCENT)
                } else {
                    "".into()
                },
                strong(text, selected),
            ])));
        }
        self.scroll.select(Some(selected_row));
        // The padding keeps a group's heading in view with its first item.
        f.render_stateful_widget(List::new(rows).scroll_padding(1), area, &mut self.scroll);
    }
}

fn draw_comparison(f: &mut Frame, area: Rect, item: &Item) {
    let width = area.width as usize;
    let words: HashSet<String> = tokens(&item.text).into_iter().collect();
    let found: HashSet<String> = tokens(&item.evidence)
        .into_iter()
        .filter(|w| words.contains(w))
        .collect();
    let (mark, name, color) = look(item.status);
    let verdict = match item.status {
        Status::Missing => "Not found in the summary.",
        // A close match is only held back when the summary dropped the negation.
        Status::Unclear if item.kind == Kind::Rule && item.score >= 0.8 => {
            "Topic found, but not the “don't”."
        }
        Status::Unclear => "Partly found. You decide.",
        Status::Kept => "Found in the summary.",
    };
    let before = match item.kind {
        Kind::Rule | Kind::Request => "You said",
        Kind::Decision => "You decided",
        Kind::File => "Claude changed",
        Kind::Failure => "Claude tried",
    };
    let mut lines = vec![
        Line::from(vec![
            format!(" {mark} {} ", name.to_uppercase())
                .fg(color)
                .reversed()
                .bold(),
            "  ".into(),
            verdict.fg(DIM),
        ]),
        Line::default(),
        Line::from(before.fg(DIM).bold()),
    ];
    // Share the space by need: a short side leaves its lines to the long one.
    let height = area.height as usize;
    let meter = item.kind != Kind::File && height >= 10;
    let room = height.saturating_sub(if meter { 7 } else { 5 }).max(2);
    let evidence = if item.evidence.is_empty() {
        vec![Line::from(vec![
            "▎ ".fg(DIM),
            "Nothing similar.".fg(DIM).italic(),
        ])]
    } else {
        quote(&item.evidence, &found, width, DIM)
    };
    let text = quote(&item.text, &found, width, color);
    let for_text = text.len().min(room - evidence.len().min(room / 2));
    lines.extend(shorten(text, for_text, width));
    lines.push(Line::default());
    lines.push(Line::from("Closest in the summary".fg(DIM).bold()));
    lines.extend(shorten(evidence, room - for_text, width));
    if meter {
        let full = (item.score * 10.0).round().clamp(0.0, 10.0) as usize;
        lines.push(Line::default());
        lines.push(Line::from(vec![
            "▰".repeat(full).green(),
            "▱".repeat(10 - full).fg(DIM),
            format!("  {:.0}% match", item.score * 100.0).fg(DIM),
            if found.is_empty() {
                "".into()
            } else {
                ", shared words in ".fg(DIM)
            },
            if found.is_empty() {
                "".into()
            } else {
                "green".green()
            },
        ]));
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn draw_stats(f: &mut Frame, area: Rect, s: &Stats) {
    let [head, body, foot] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .areas(area);
    header(
        f,
        head,
        vec!["All your sessions".into()],
        format!(
            "{} · {} → {} tokens on average",
            plural(s.compactions, "compaction"),
            short(s.tokens_before),
            short(s.tokens_after)
        ),
    );
    let width = body.width as usize;
    let bar = width.saturating_sub(24 + 26).clamp(4, 50);
    let mut lines = vec![Line::from("What the summary kept".bold()), Line::default()];
    for (name, t) in &s.details {
        let counts = [t.missing, t.unclear, t.kept];
        let mut line = vec![format!("{name:<24}").into()];
        line.extend(stacked(counts, bar));
        line.push(format!("  {} of {} kept", t.kept, counts.iter().sum::<usize>()).fg(DIM));
        lines.push(Line::from(line));
    }
    let mut legend = vec![" ".repeat(24).into()];
    for (status, shape) in STATUSES.into_iter().rev().zip(["■ ", "◧ ", "□ "]) {
        let (_, name, color) = look(status);
        legend.push(shape.fg(color));
        legend.push(format!("{name}   ").fg(DIM));
    }
    lines.extend([
        Line::default(),
        Line::from(legend),
        Line::default(),
        Line::default(),
    ]);

    let (after, usual) = (&s.reopened.after_compaction, &s.reopened.ordinary);
    lines.push(Line::from("Files Claude opened again".bold()));
    lines.push(Line::from(
        format!("Already seen, then viewed again within {AHEAD} tool calls").fg(DIM),
    ));
    lines.push(Line::default());
    if after.points == 0 || usual.points == 0 {
        lines.push(Line::from(
            "Not enough tool calls around a compaction to compare.",
        ));
    } else {
        let most = after.files.max(usual.files).max(0.1);
        for (name, a, color) in [
            ("After compacting", after, ACCENT),
            ("Normally", usual, DIM),
        ] {
            let filled = (a.files / most * bar as f64).round() as usize;
            lines.push(Line::from(vec![
                format!("{name:<24}").into(),
                "━".repeat(filled).fg(color).bold(),
                " ".repeat(bar - filled.min(bar)).into(),
                format!("  {:.1} files", a.files).into(),
                format!(", {:.0} tokens", a.tokens).fg(DIM),
            ]));
        }
        if after.points < 10 {
            lines.push(Line::default());
            lines.push(Line::from(
                format!(
                    "Based on only {}, so read this loosely.",
                    plural(after.points, "compaction")
                )
                .fg(DIM),
            ));
        }
    }
    f.render_widget(Paragraph::new(lines), body);
    footer(
        f,
        foot,
        &[("esc", "back"), ("?", "help"), ("q", "quit")],
        "",
    );
}

fn draw_help(f: &mut Frame) {
    const KEYS: &[(&str, &str)] = &[
        ("↑ ↓", "move"),
        ("← →", "previous or next compaction"),
        ("enter", "open a session"),
        ("space", "pick a detail to copy"),
        ("c", "copy picked details, or all missing"),
        ("a", "show or hide what was kept"),
        ("s", "stats for all sessions"),
        ("esc", "back"),
        ("q", "quit"),
    ];
    let mut lines: Vec<Line> = KEYS
        .iter()
        .map(|(key, what)| Line::from(vec![format!("{key:<8}").fg(ACCENT).bold(), (*what).into()]))
        .collect();
    lines.push(Line::default());
    for (status, what) in [
        (Status::Missing, "not found in the summary"),
        (Status::Unclear, "partly found, check it yourself"),
        (Status::Kept, "found in the summary"),
    ] {
        let (mark, _, color) = look(status);
        lines.push(Line::from(vec![
            format!("{mark:<8}").fg(color).bold(),
            what.into(),
        ]));
    }
    let [area] = Layout::vertical([Constraint::Length(lines.len() as u16 + 4)])
        .flex(Flex::Center)
        .areas(f.area());
    let [area] = Layout::horizontal([Constraint::Length(51)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(DIM))
                .title(" Keys ".bold())
                .padding(Padding::new(2, 2, 1, 1)),
        ),
        area,
    );
}

fn look(status: Status) -> (char, &'static str, Color) {
    match status {
        Status::Missing => ('✗', "missing", Color::Red),
        Status::Unclear => ('~', "unclear", Color::Yellow),
        Status::Kept => ('✓', "kept", Color::Green),
    }
}

/// The name on the left, a note on the right if it fits.
fn header(f: &mut Frame, area: Rect, title: Vec<Span<'static>>, note: String) {
    let mut left = vec!["amnesia".fg(ACCENT).bold(), "   ".into()];
    left.extend(title);
    let left = Line::from(left);
    let row = Rect {
        height: area.height.min(1),
        ..area
    };
    if left.width() + note.chars().count() + 3 <= row.width as usize {
        f.render_widget(Line::from(note.fg(DIM)).right_aligned(), row);
    }
    f.render_widget(left, row);
}

/// Key hints on the last row. Those that do not fit are left out.
fn footer(f: &mut Frame, area: Rect, keys: &[(&str, &str)], message: &str) {
    let mut line = Line::default();
    if message.is_empty() {
        for (key, what) in keys {
            let width = line.width() + key.chars().count() + what.chars().count() + 1;
            if width > area.width as usize {
                break;
            }
            line.push_span(key.to_string().bold());
            line.push_span(format!(" {what}   ").fg(DIM));
        }
    } else {
        line.push_span(message.to_string().green().bold());
    }
    let row = Rect {
        y: area.bottom().saturating_sub(1),
        height: area.height.min(1),
        ..area
    };
    f.render_widget(line, row);
}

fn pointer(selected: bool) -> Span<'static> {
    if selected {
        "▌ ".fg(ACCENT).bold()
    } else {
        "  ".into()
    }
}

fn strong(text: String, selected: bool) -> Span<'static> {
    if selected { text.bold() } else { text.into() }
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Keeps the end of the text.
fn clip_start(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let tail: String = s.chars().skip(count - max.saturating_sub(1)).collect();
    format!("…{tail}")
}

/// Missing, unclear and kept as one bar, kept first. Anything above zero gets
/// at least one cell, so a single loss is never rounded away. The shapes differ
/// too, so the bar can be read without telling red from green.
fn stacked(counts: [usize; 3], width: usize) -> Vec<Span<'static>> {
    let total: usize = counts.iter().sum();
    if total == 0 {
        return vec!["╌".repeat(width).fg(DIM)];
    }
    let cells = |n: usize| {
        if n == 0 {
            0
        } else {
            (n * width / total).max(1)
        }
    };
    let missing = cells(counts[0]).min(width);
    let unclear = cells(counts[1]).min(width - missing);
    // Rounding leftovers go to the largest share.
    let rest = width - missing - unclear;
    let (missing, unclear, kept) = match (counts[2], counts[1]) {
        (0, 0) => (width, 0, 0),
        (0, _) => (missing, width - missing, 0),
        _ => (missing, unclear, rest),
    };
    vec![
        "■".repeat(kept).fg(Color::Green),
        "◧".repeat(unclear).fg(Color::Yellow),
        "□".repeat(missing).fg(Color::Red),
    ]
}

/// The first `max` lines, with a mark if some were cut.
fn shorten(mut lines: Vec<Line<'static>>, max: usize, width: usize) -> Vec<Line<'static>> {
    let max = max.max(1);
    if lines.len() > max {
        lines.truncate(max);
        let last = lines.last_mut().expect("keeps at least one line");
        while last.spans.len() > 1
            && (last.width() + 2 > width || last.spans.last().is_some_and(|s| s.content == " "))
        {
            last.spans.pop();
        }
        last.push_span(" …".fg(DIM));
    }
    lines
}

/// Wrapped text with a bar on its left. Words in `found` are green.
fn quote(text: &str, found: &HashSet<String>, width: usize, bar: Color) -> Vec<Line<'static>> {
    let start = || Line::from("▎ ".fg(bar));
    let width = width.max(4);
    let mut lines = vec![start()];
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        loop {
            let used = lines.last().map_or(0, Line::width);
            let gap = usize::from(used > 2);
            let size = Span::raw(word.as_str()).width();
            if used + gap + size <= width {
                let line = lines.last_mut().expect("starts with one line");
                if gap == 1 {
                    line.push_span(" ");
                }
                for span in highlight(&word, found) {
                    line.push_span(span);
                }
                break;
            }
            if used > 2 {
                lines.push(start());
                continue;
            }
            // Wider than a whole line: a long path or URL.
            let mut head = String::new();
            while let Some(c) = word.chars().next() {
                if !head.is_empty() && 2 + Span::raw(format!("{head}{c}")).width() > width {
                    break;
                }
                head.push(c);
                word.remove(0);
            }
            lines
                .last_mut()
                .expect("starts with one line")
                .push_span(head);
            if word.is_empty() {
                break;
            }
            lines.push(start());
        }
    }
    lines
}

/// Shows in green the words that survived.
fn highlight(text: &str, found: &HashSet<String>) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for word in text.split_inclusive(|c: char| !c.is_alphanumeric()) {
        let bare = word.trim_end_matches(|c: char| !c.is_alphanumeric());
        let tail = &word[bare.len()..];
        if !bare.is_empty() && found.contains(&stem(&bare.to_lowercase())) {
            spans.push(bare.to_string().green());
            spans.push(tail.to_string().into());
        } else {
            spans.push(word.to_string().into());
        }
    }
    spans
}

fn copy_to_clipboard(text: &str) -> Result<()> {
    let mut tools: Vec<(&str, &[&str])> = Vec::new();
    if cfg!(target_os = "macos") {
        tools.push(("pbcopy", &[]));
    } else if cfg!(windows) {
        tools.push(("clip", &[]));
    } else {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            tools.push(("wl-copy", &[]));
        }
        if std::env::var_os("DISPLAY").is_some() {
            tools.push(("xclip", &["-selection", "clipboard"]));
            tools.push(("xsel", &["--clipboard", "--input"]));
        }
    }
    for (tool, args) in tools {
        let Ok(mut child) = Command::new(tool)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
        if child.wait()?.success() && sent {
            return Ok(());
        }
    }
    // Over SSH the terminal itself can usually do it.
    let mut out = std::io::stdout();
    write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
    out.flush()?;
    Ok(())
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .chain([0u8, 0].iter())
            .take(3)
            .fold(0u32, |n, b| n << 8 | u32::from(*b));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        t.backend().to_string()
    }

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn demo_shows_both_sides() {
        let mut app = App::new(vec![crate::demo()]);
        let s = screen(&mut app, 120, 30);
        for part in [
            "2 missing",
            "95% cleared",
            "Rules you gave",
            "You said",
            "Closest in the summary",
        ] {
            assert!(
                s.contains(part) || s.contains(&part.replace(' ', "  ")),
                "{part}\n{s}"
            );
        }
    }

    #[test]
    fn every_key_is_safe_at_every_size() {
        let mut app = App::new(vec![crate::demo(), crate::demo()]);
        for key in "sj?xsjjkkl?xajjjjjjjjjjjjjjj hhhsslllaakkk c?x".chars() {
            // Copying would overwrite the clipboard of whoever runs the tests.
            if key != 'c' {
                app.key(KeyCode::Char(key));
            }
            for (w, h) in [(1, 1), (3, 40), (20, 5), (59, 15), (80, 24), (200, 60)] {
                screen(&mut app, w, h);
            }
        }
        app.key(KeyCode::Esc);
        assert!(app.open.is_none());
    }

    #[test]
    fn a_single_loss_is_visible_in_the_bar() {
        let width = |spans: &[Span], i: usize| spans[i].width();
        let bar = stacked([1, 0, 999], 10);
        assert_eq!((width(&bar, 0), width(&bar, 2)), (9, 1));
        for counts in [[0, 0, 0], [5, 0, 0], [1, 1, 0], [1, 1, 1], [0, 3, 9]] {
            for w in [1, 2, 7, 30] {
                let total: usize = stacked(counts, w).iter().map(Span::width).sum();
                assert_eq!(total, w, "{counts:?} at {w}");
            }
        }
    }

    #[test]
    fn quotes_wrap_and_break_long_words() {
        let none = HashSet::new();
        assert_eq!(
            text(&quote("one two three", &none, 9, DIM)),
            ["▎ one two", "▎ three"]
        );
        assert_eq!(
            text(&quote("abcdefghij", &none, 7, DIM)),
            ["▎ abcde", "▎ fghij"]
        );
        let cut = text(&shorten(quote("one two three four", &none, 9, DIM), 1, 9));
        assert_eq!(cut.len(), 1);
        assert_eq!(cut[0], "▎ one …");
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
    }
}
