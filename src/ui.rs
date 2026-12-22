//! The interactive interface.

use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Padding, Paragraph, Wrap};

use crate::analyze::{Item, Report, Status, analyze, clean, clip, restore_note, stem, tokens};
use crate::log::Session;
use crate::{ago, tokens as short};

const DIM: Color = Color::DarkGray;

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
    session_list: ListState,
    open: Option<Detail>,
    quit: bool,
}

/// One open session.
struct Detail {
    session: usize,
    compaction: usize,
    reports: Vec<Report>,
    list: ListState,
    show_all: bool,
    picked: HashSet<usize>,
    message: String,
}

impl App {
    fn new(sessions: Vec<Session>) -> Self {
        let mut app = Self {
            session_list: ListState::default().with_selected(Some(0)),
            open: None,
            quit: false,
            sessions,
        };
        // With a single session there is nothing to choose.
        if app.sessions.len() == 1 {
            app.open_selected();
        }
        app
    }

    fn open_selected(&mut self) {
        let Some(i) = self.session_list.selected() else {
            return;
        };
        let Some(session) = self.sessions.get(i) else {
            return;
        };
        let reports: Vec<_> = session.compactions.iter().map(analyze).collect();
        self.open = Some(Detail {
            session: i,
            compaction: reports.len() - 1,
            reports,
            list: ListState::default().with_selected(Some(0)),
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
        let Some(d) = &mut self.open else {
            match key {
                KeyCode::Up | KeyCode::Char('k') => self.session_list.select_previous(),
                KeyCode::Down | KeyCode::Char('j') => {
                    let next = self.session_list.selected().map_or(0, |i| i + 1);
                    self.session_list
                        .select(Some(next.min(self.sessions.len().saturating_sub(1))));
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open_selected(),
                KeyCode::Esc => self.quit = true,
                _ => {}
            }
            return;
        };
        d.message.clear();
        match key {
            KeyCode::Esc | KeyCode::Backspace => {
                if self.sessions.len() > 1 {
                    self.open = None;
                } else {
                    self.quit = true;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => d.list.select_previous(),
            KeyCode::Down | KeyCode::Char('j') => {
                let next = d.list.selected().map_or(0, |i| i + 1);
                d.list
                    .select(Some(next.min(d.visible().len().saturating_sub(1))));
            }
            KeyCode::Left | KeyCode::Char('h') => d.go_to(d.compaction.saturating_sub(1)),
            KeyCode::Right | KeyCode::Char('l') => {
                d.go_to((d.compaction + 1).min(d.reports.len() - 1));
            }
            KeyCode::Char('a') => {
                d.show_all = !d.show_all;
                d.list.select(Some(0));
            }
            KeyCode::Char(' ') => {
                if let Some(i) = d.selected()
                    && !d.picked.remove(&i)
                {
                    d.picked.insert(i);
                }
            }
            KeyCode::Char('c') => d.copy(),
            _ => {}
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        match &mut self.open {
            Some(d) => d.draw(f, &self.sessions[d.session]),
            None => draw_sessions(f, &self.sessions, &mut self.session_list),
        }
    }
}

fn draw_sessions(f: &mut Frame, sessions: &[Session], state: &mut ListState) {
    let [head, body, foot] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(f.area());
    f.render_widget(
        Line::from(vec![
            " amnesia ".bold().reversed(),
            "  sessions that were compacted".fg(DIM),
        ]),
        head,
    );
    let rows = sessions.iter().map(|s| {
        let last = s.compactions.last();
        let title = if s.title.is_empty() { &s.id } else { &s.title };
        let count = s.compactions.len();
        ListItem::new(Line::from(vec![
            format!("{:>4}  ", ago(s.modified)).fg(DIM),
            format!("{:<26}", clip(&clean(&s.project), 25)).cyan(),
            format!("{:<44}", clip(&clean(title), 43)).into(),
            format!(
                "{count:>2} compaction{}",
                if count == 1 { " " } else { "s" }
            )
            .into(),
            last.map(|c| format!("   last {} → {}", short(c.pre_tokens), short(c.post_tokens)))
                .unwrap_or_default()
                .fg(DIM),
        ]))
    });
    f.render_stateful_widget(
        List::new(rows)
            .highlight_symbol("▌")
            .highlight_style(Style::new().add_modifier(Modifier::BOLD).bg(Color::Black)),
        body,
        state,
    );
    keys(
        f,
        foot,
        &[("↑↓", "move"), ("enter", "open"), ("q", "quit")],
        "",
    );
}

impl Detail {
    fn report(&self) -> &Report {
        &self.reports[self.compaction]
    }

    /// Indices of the items shown with the current filter.
    fn visible(&self) -> Vec<usize> {
        (0..self.report().items.len())
            .filter(|&i| self.show_all || self.report().items[i].status != Status::Kept)
            .collect()
    }

    fn selected(&self) -> Option<usize> {
        self.visible().get(self.list.selected()?).copied()
    }

    fn go_to(&mut self, compaction: usize) {
        if compaction != self.compaction {
            self.compaction = compaction;
            self.picked.clear();
            self.list = ListState::default().with_selected(Some(0));
        }
    }

    fn copy(&mut self) {
        let items: Vec<&Item> = self
            .report()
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
            "nothing to copy".into()
        } else {
            match copy_to_clipboard(&restore_note(items.iter().copied())) {
                Ok(()) => format!("copied {} details, paste them into Claude", items.len()),
                Err(e) => format!("could not copy: {e}"),
            }
        };
    }

    fn draw(&mut self, f: &mut Frame, session: &Session) {
        let [head, timeline, body, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(4),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .areas(f.area());
        let title = if session.title.is_empty() {
            &session.id
        } else {
            &session.title
        };
        f.render_widget(
            Line::from(vec![
                " amnesia ".bold().reversed(),
                format!("  {}", clean(&session.project)).cyan(),
                format!("  {}", clean(title)).into(),
            ]),
            head,
        );
        self.draw_timeline(f, timeline, session);

        // Side by side when there is room, stacked otherwise.
        let split = [Constraint::Percentage(50), Constraint::Percentage(50)];
        let [left, right] = if body.width >= 90 {
            Layout::horizontal(split).areas(body)
        } else {
            Layout::vertical(split).areas(body)
        };
        self.draw_items(f, left);
        self.draw_evidence(f, right);
        keys(
            f,
            foot,
            &[
                ("↑↓", "move"),
                ("←→", "compaction"),
                ("space", "pick"),
                ("c", "copy missing"),
                (
                    "a",
                    if self.show_all {
                        "hide kept"
                    } else {
                        "show kept"
                    },
                ),
                ("esc", "back"),
            ],
            &self.message,
        );
    }

    fn draw_timeline(&self, f: &mut Frame, area: Rect, session: &Session) {
        let r = self.report();
        let c = &session.compactions[self.compaction];
        let mut tabs = vec![Span::from(" ")];
        // Keep the current tab on screen in sessions with many compactions.
        let fit = (area.width as usize / 16).max(1);
        let start = (self.compaction + 1).saturating_sub(fit);
        for (i, r) in self.reports.iter().enumerate().skip(start).take(fit) {
            let label = format!(
                " #{} {}→{} ",
                i + 1,
                short(r.pre_tokens),
                short(r.post_tokens)
            );
            tabs.push(if i == self.compaction {
                label.bold().black().on_cyan()
            } else {
                label.fg(DIM)
            });
            tabs.push(" ".into());
        }
        let total = r.items.len().max(1);
        let width = (area.width as usize).saturating_sub(4).min(60);
        let bar = |status| "█".repeat(r.count(status) * width / total);
        let when = c.timestamp.get(..16).unwrap_or_default().replace('T', " ");
        f.render_widget(
            Paragraph::new(vec![
                Line::from(tabs),
                Line::from(vec![
                    "  ".into(),
                    bar(Status::Missing).red(),
                    bar(Status::Unclear).yellow(),
                    bar(Status::Kept).green(),
                ]),
                Line::from(vec![
                    format!("  {} missing", r.count(Status::Missing))
                        .red()
                        .bold(),
                    format!("  {} unclear", r.count(Status::Unclear)).yellow(),
                    format!("  {} kept", r.count(Status::Kept)).green(),
                    format!("   {} {when} UTC", if c.auto { "auto" } else { "manual" }).fg(DIM),
                ]),
            ]),
            area,
        );
    }

    fn draw_items(&mut self, f: &mut Frame, area: Rect) {
        let visible = self.visible();
        if visible.is_empty() {
            f.render_widget(
                Paragraph::new("Nothing was lost here. Press a to see what was kept.")
                    .wrap(Wrap { trim: true })
                    .block(panel(" Forgotten ")),
                area,
            );
            return;
        }
        let rows: Vec<ListItem> = visible
            .iter()
            .map(|&i| {
                let item = &self.report().items[i];
                let (mark, color) = look(item.status);
                ListItem::new(Line::from(vec![
                    if self.picked.contains(&i) {
                        "● ".cyan()
                    } else {
                        "  ".into()
                    },
                    format!("{mark} ").fg(color),
                    format!("{:<9}", item.kind.label()).fg(DIM),
                    clip(&item.text, 300).into(),
                ]))
            })
            .collect();
        let title = if self.show_all {
            " Everything "
        } else {
            " Forgotten "
        };
        f.render_stateful_widget(
            List::new(rows)
                .block(panel(title))
                .highlight_style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)),
            area,
            &mut self.list,
        );
    }

    fn draw_evidence(&self, f: &mut Frame, area: Rect) {
        let Some(item) = self.selected().map(|i| &self.report().items[i]) else {
            f.render_widget(panel(" Compare "), area);
            return;
        };
        let words: HashSet<String> = tokens(&item.text).into_iter().collect();
        let found: HashSet<String> = tokens(&item.evidence)
            .into_iter()
            .filter(|w| words.contains(w))
            .collect();
        let (_, color) = look(item.status);
        let closest = if item.evidence.is_empty() {
            Line::from("Nothing similar.".red())
        } else {
            highlight(&item.evidence, &found)
        };
        f.render_widget(
            Paragraph::new(vec![
                Line::from("BEFORE".bold().fg(DIM)),
                highlight(&item.text, &found),
                Line::default(),
                Line::from("CLOSEST IN THE SUMMARY".bold().fg(DIM)),
                closest,
                Line::default(),
                Line::from(match item.status {
                    Status::Missing => "missing",
                    Status::Unclear => "unclear",
                    Status::Kept => "kept",
                })
                .fg(color)
                .bold(),
            ])
            .wrap(Wrap { trim: true })
            .block(panel(" Compare ")),
            area,
        );
    }
}

fn look(status: Status) -> (char, Color) {
    match status {
        Status::Missing => ('✗', Color::Red),
        Status::Unclear => ('~', Color::Yellow),
        Status::Kept => ('✓', Color::Green),
    }
}

fn panel(title: &str) -> Block<'_> {
    Block::bordered()
        .border_style(Style::new().fg(DIM))
        .title(title.bold())
        .padding(Padding::horizontal(1))
}

fn keys(f: &mut Frame, area: Rect, keys: &[(&'static str, &'static str)], message: &str) {
    let mut spans = vec![Span::from(" ")];
    if message.is_empty() {
        for (key, what) in keys {
            spans.push(key.bold());
            spans.push(format!(" {what}   ").fg(DIM));
        }
    } else {
        spans.push(message.to_string().green().bold());
    }
    f.render_widget(Line::from(spans), area);
}

/// Shows in green the words that survived.
fn highlight(text: &str, found: &HashSet<String>) -> Line<'static> {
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
    Line::from(spans)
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

    #[test]
    fn demo_shows_both_sides() {
        let mut app = App::new(vec![crate::demo()]);
        let s = screen(&mut app, 120, 30);
        assert!(s.contains("missing"), "{s}");
        assert!(s.contains("CLOSEST IN THE SUMMARY"), "{s}");
    }

    #[test]
    fn every_key_is_safe_at_every_size() {
        let mut app = App::new(vec![crate::demo(), crate::demo()]);
        for key in "jjkklajjjjjjjjjjjjjjj hhhlllaakkk ".chars() {
            app.key(KeyCode::Char(key));
            for (w, h) in [(1, 1), (20, 5), (80, 24), (200, 60)] {
                screen(&mut app, w, h);
            }
        }
        app.key(KeyCode::Esc);
        assert!(app.open.is_none());
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
    }
}
