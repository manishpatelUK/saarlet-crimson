//! Drawing: the transcript, the edit strip, the status line, the input box, the approval panel and
//! the diff view.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Entry, Overlay, Pending, Reply, ToolLine};
use crate::markdown::{self, ACCENT, wrap, wrap_prefixed};
use crimson_tools::{Effect, Mode};

const SPIN: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
const GREEN: Color = Color::Rgb(90, 180, 90);
const RED: Color = Color::Rgb(220, 80, 80);

fn dim() -> Style {
    Style::default().add_modifier(Modifier::DIM)
}

/// Draws the whole screen. `tick` animates the spinner.
pub fn draw(f: &mut Frame, app: &mut App, tick: usize) {
    let area = f.area();
    let width = area.width.saturating_sub(2).max(10);
    if let Some(Overlay::Diff { text, scroll }) = &mut app.overlay {
        let h = area.height.saturating_sub(1) as usize;
        app.page = h;
        let lines = diff_lines(text, width);
        *scroll = (*scroll).min(lines.len().saturating_sub(h));
        let shown: Vec<Line> = lines.into_iter().skip(*scroll).take(h).collect();
        let [body, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
        f.render_widget(Paragraph::new(shown), Rect { x: body.x + 1, width, ..body });
        f.render_widget(
            Paragraph::new(Line::styled(" Changes in this session · ↑↓ PgUp PgDn scroll · Esc closes", dim())),
            foot,
        );
        return;
    }

    let (input_lines, cursor) = input_rows(app, width);
    let input_h = if app.pending.is_some() { 0 } else { (input_lines.len() as u16).clamp(1, 8) };
    let strip_h = if app.files.is_empty() { 0 } else { 1 };
    let agents_h = app.agents.len().min(4) as u16;
    let panel_h = match &app.pending {
        Some(_) => (area.height / 2).max(6),
        None => 0,
    };
    let [body, agents, panel, strip, status, rule, input] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(agents_h),
        Constraint::Length(panel_h),
        Constraint::Length(strip_h),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(input_h),
    ])
    .areas(area);

    // Transcript, bottom-aligned, scrolled up by `app.scroll` rows.
    let lines = transcript(app, width, tick);
    let h = body.height as usize;
    app.page = h;
    app.scroll = app.scroll.min(lines.len().saturating_sub(h));
    let end = lines.len() - app.scroll;
    let start = end.saturating_sub(h);
    let shown: Vec<Line> = lines[start..end].to_vec();
    let pad = h.saturating_sub(shown.len()) as u16;
    f.render_widget(Paragraph::new(shown), Rect { x: body.x + 1, y: body.y + pad, width, height: body.height - pad });

    if agents_h > 0 {
        let mut rows: Vec<Line> = app
            .agents
            .iter()
            .take(4)
            .map(|(id, _, doing)| {
                Line::from(vec![
                    Span::styled(format!(" {} ", SPIN[tick % SPIN.len()]), Style::default().fg(ACCENT)),
                    Span::styled(id.clone(), Style::default().add_modifier(Modifier::BOLD)),
                    Span::styled(format!("  {}", crimson_tools::shorten::line(doing, width as usize - 20)), dim()),
                ])
            })
            .collect();
        if app.agents.len() > 4 {
            rows.pop();
            rows.push(Line::styled(format!("   … and {} more agents", app.agents.len() - 3), dim()));
        }
        f.render_widget(Paragraph::new(rows), agents);
    }
    if let Some(p) = &mut app.pending {
        f.render_widget(Clear, panel);
        approval_panel(f, p, panel, width);
    }
    if strip_h > 0 {
        f.render_widget(Paragraph::new(edit_strip(app, area.width)), strip);
    }
    f.render_widget(Paragraph::new(status_line(app, tick, area.width)), status);
    f.render_widget(Paragraph::new(Line::styled("─".repeat(area.width as usize), dim())), rule);

    if input_h > 0 {
        let (crow, ccol) = cursor;
        let first = (crow + 1).saturating_sub(input_h as usize);
        let rows: Vec<Line> = input_lines.into_iter().skip(first).take(input_h as usize).collect();
        f.render_widget(Paragraph::new(rows), input);
        f.set_cursor_position(Position { x: input.x + ccol as u16, y: input.y + (crow - first) as u16 });
    }
}

fn approval_panel(f: &mut Frame, p: &mut Pending, area: Rect, width: u16) {
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let mut head = vec![Line::from(vec![
        Span::styled("─ ", dim()),
        Span::styled("Allow? ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        Span::styled(p.request.title.clone(), bold),
        Span::styled(
            if p.request.agent == "lead" { String::new() } else { format!("  (asked by {})", p.request.agent) },
            dim(),
        ),
    ])];
    if let Some(w) = &p.request.why {
        head.extend(wrap(&[Span::styled(w.clone(), Style::default().fg(Color::Yellow))], width));
    }
    let body: Vec<Line> = match &p.request.effect {
        Effect::Change(c) => diff_lines(&c.diff(), width),
        Effect::Command { command, timeout } => {
            let mut v = wrap_prefixed(
                &[Span::styled(command.clone(), Style::default().fg(markdown::CODE))],
                width,
                &[Span::styled("$ ", dim())],
                &[Span::raw("  ")],
                true,
            );
            v.push(Line::styled(format!("runs in the project folder; stopped after {} s", timeout.as_secs()), dim()));
            v
        }
        Effect::Web { host, what } => vec![
            Line::raw(what.clone()),
            Line::styled(format!("This sends a request to {host}, outside your network."), dim()),
        ],
        Effect::Read => Vec::new(),
    };
    let foot = match &p.reason {
        Some(r) => Line::from(vec![
            Span::styled("Why not? (Enter sends, Esc goes back) ", dim()),
            Span::raw(r.clone()),
            Span::styled("▏", Style::default().fg(ACCENT)),
        ]),
        None => {
            let always = match &p.request.effect {
                Effect::Command { command, .. } => match crimson_tools::Permissions::suggest_prefix(command) {
                    p if p.is_empty() => "same as yes (no safe prefix to allow)".into(),
                    p => format!("always allow `{p}`"),
                },
                Effect::Web { host, .. } => format!("allow {host} for this session"),
                _ => "allow all edits (auto-edit)".into(),
            };
            Line::from(vec![
                Span::styled(" y ", Style::default().fg(Color::Black).bg(GREEN)),
                Span::raw(" yes   "),
                Span::styled(" a ", Style::default().fg(Color::Black).bg(GREEN)),
                Span::raw(format!(" {always}   ")),
                Span::styled(" n ", Style::default().fg(Color::Black).bg(RED)),
                Span::raw(" no, and say why   "),
                Span::styled("Esc no · ↑↓ scroll", dim()),
            ])
        }
    };
    let room = (area.height as usize).saturating_sub(head.len() + 1);
    p.scroll = p.scroll.min(body.len().saturating_sub(room));
    let mut lines = head;
    lines.extend(body.into_iter().skip(p.scroll).take(room));
    while lines.len() < area.height as usize - 1 {
        lines.push(Line::raw(""));
    }
    lines.push(foot);
    f.render_widget(Paragraph::new(lines), Rect { x: area.x + 1, width, ..area });
}

/// A unified diff, coloured.
fn diff_lines(text: &str, width: u16) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for l in text.lines() {
        let style = if l.starts_with("+++") || l.starts_with("---") {
            Style::default().add_modifier(Modifier::BOLD)
        } else if l.starts_with('+') {
            Style::default().fg(GREEN)
        } else if l.starts_with('-') {
            Style::default().fg(RED)
        } else if l.starts_with("@@") {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        };
        out.extend(wrap_prefixed(&[Span::styled(l.to_string(), style)], width, &[], &[], true));
    }
    out
}

fn edit_strip(app: &App, width: u16) -> Line<'static> {
    let mut spans = vec![Span::styled(" changed: ", dim())];
    let mut used = 10;
    for (i, f) in app.files.iter().enumerate() {
        let (a, r) = f.counts();
        let item = format!("{} +{a} −{r}", f.rel);
        if used + item.width() + 3 > width as usize - 18 {
            spans.push(Span::styled(format!("… {} more", app.files.len() - i), dim()));
            break;
        }
        if i > 0 {
            spans.push(Span::styled(" · ", dim()));
            used += 3;
        }
        spans.push(Span::raw(f.rel.clone()));
        spans.push(Span::styled(format!(" +{a}"), Style::default().fg(GREEN)));
        spans.push(Span::styled(format!(" −{r}"), Style::default().fg(RED)));
        used += item.width();
    }
    spans.push(Span::styled("   Ctrl+O diff · /undo", dim()));
    Line::from(spans)
}

fn input_rows(app: &App, width: u16) -> (Vec<Line<'static>>, (usize, usize)) {
    let mark = Style::default().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut rows = Vec::new();
    let mut cursor = (0, 2);
    let mut offset = 0;
    for (i, line) in app.input.split('\n').enumerate() {
        let prefix = if i == 0 { Span::styled("› ", mark) } else { Span::raw("  ") };
        let w = (width as usize).max(4);
        let mut row = String::new();
        let mut row_w = 0;
        let mut pieces: Vec<(usize, String)> = Vec::new();
        let mut row_start = 0;
        for (b, c) in line.char_indices() {
            let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if row_w + cw > w {
                pieces.push((row_start, std::mem::take(&mut row)));
                row_w = 0;
                row_start = b;
            }
            row.push(c);
            row_w += cw;
        }
        pieces.push((row_start, row));
        let base = rows.len();
        for (k, (start, text)) in pieces.iter().enumerate() {
            let p = if k == 0 { prefix.clone() } else { Span::raw("  ") };
            rows.push(Line::from(vec![p, Span::raw(text.clone())]));
            let abs = offset + start;
            let next_start = pieces.get(k + 1).map(|(s, _)| offset + s).unwrap_or(offset + line.len() + 1);
            if app.cursor >= abs && app.cursor < next_start {
                cursor = (base + k, 2 + app.input[abs..app.cursor].width());
            }
        }
        offset += line.len() + 1;
    }
    if app.input.is_empty() {
        let hint = if app.model.is_none() {
            "/model to pick a model · /help"
        } else if app.busy {
            "Esc stops · type the next request while you wait"
        } else {
            "Ask for a change, or ask about the code · /help"
        };
        rows[0] = Line::from(vec![Span::styled("› ", mark), Span::styled(hint, dim())]);
        cursor = (0, 2);
    }
    (rows, cursor)
}

fn status_line(app: &App, tick: usize, width: u16) -> Line<'static> {
    let mut left = vec![Span::styled(" crimson ", Style::default().fg(Color::Black).bg(ACCENT)), Span::raw(" ")];
    let (mode_style, mode) = match app.mode {
        Mode::Ask => (Style::default().fg(GREEN), "ask"),
        Mode::AutoEdit => (Style::default().fg(Color::Yellow), "auto-edit"),
        Mode::Auto => (Style::default().fg(RED).add_modifier(Modifier::BOLD), "auto"),
    };
    left.push(Span::styled(mode, mode_style));
    left.push(Span::styled(" · ", dim()));
    match &app.model {
        Some(m) => left.push(Span::styled(m.clone(), Style::default().add_modifier(Modifier::BOLD))),
        None => left.push(Span::styled("no model", dim())),
    }
    let (used, limit) = app.context;
    if used > 0 && limit > 0 {
        left.push(Span::styled(format!(" · {}% of context", (used as usize * 100 / limit).min(100)), dim()));
    }
    if app.edits_open > 0 {
        let s = if app.edits_open == 1 { "" } else { "s" };
        left.push(Span::styled(
            format!(" · {} edit request{s} open", app.edits_open),
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(c) = &app.codemaster {
        left.push(Span::styled(format!(" · {c}"), Style::default().fg(Color::Magenta)));
    }
    match app.serving {
        Some(false) => left.push(Span::styled(" · node not serving", Style::default().fg(Color::Yellow))),
        None => left.push(Span::styled(" · connecting…", dim())),
        _ => {}
    }
    if app.busy {
        let state = match app.entries.iter().rev().find(|e| matches!(e, Entry::Assistant(_) | Entry::Tool(_))) {
            Some(Entry::Assistant(r)) if r.live && r.in_thinking => "thinking",
            Some(Entry::Assistant(r)) if r.live && r.first_token.is_some() => "writing",
            Some(Entry::Tool(t)) if t.summary.is_none() => "running a tool",
            _ => "waiting for the model",
        };
        let state = if app.pending.is_some() { "waiting for you" } else { state };
        left.push(Span::styled(format!(" · {} {state}", SPIN[tick % SPIN.len()]), Style::default().fg(ACCENT)));
    }
    let right = if app.busy {
        "Esc stop · Shift+Tab mode "
    } else if app.scroll > 0 {
        "scrolled · PgDn "
    } else {
        "Shift+Tab mode · /help "
    };
    let used_w: usize = left.iter().map(|s| s.content.width()).sum();
    let pad = (width as usize).saturating_sub(used_w + right.width());
    left.push(Span::raw(" ".repeat(pad)));
    left.push(Span::styled(right, dim()));
    Line::from(left)
}

/// Every transcript row at this width.
pub fn transcript(app: &App, width: u16, tick: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut prev_tool = false;
    for e in &app.entries {
        let is_tool = matches!(e, Entry::Tool(_));
        // Tool lines sit together; everything else is separated by a blank line.
        if !out.is_empty() && !(is_tool && prev_tool) {
            out.push(Line::raw(""));
        }
        prev_tool = is_tool;
        match e {
            Entry::User(t) => {
                let mark = Style::default().fg(ACCENT).add_modifier(Modifier::BOLD);
                for (i, l) in t.split('\n').enumerate() {
                    let p = if i == 0 { Span::styled("› ", mark) } else { Span::raw("  ") };
                    let spans = [Span::styled(l.to_string(), Style::default().add_modifier(Modifier::BOLD))];
                    out.extend(wrap_prefixed(&spans, width, &[p], &[Span::raw("  ")], false));
                }
            }
            Entry::Notice(t) => {
                for l in t.split('\n') {
                    out.extend(wrap(&[Span::styled(l.to_string(), dim())], width));
                }
            }
            Entry::Error(t) => {
                let red = Style::default().fg(RED);
                out.extend(wrap_prefixed(
                    &[Span::styled(t.clone(), red)],
                    width,
                    &[Span::styled("✗ ", red)],
                    &[Span::raw("  ")],
                    false,
                ));
            }
            Entry::Tool(t) => out.extend(tool_line(t, width, tick)),
            Entry::Plan(items) => {
                out.push(Line::styled("Plan", Style::default().add_modifier(Modifier::BOLD)));
                for it in items {
                    let (mark, style) = if it.done { ("☑ ", dim()) } else { ("☐ ", Style::default()) };
                    out.extend(wrap_prefixed(
                        &[Span::styled(it.text.clone(), style)],
                        width,
                        &[Span::styled(mark, style)],
                        &[Span::raw("  ")],
                        false,
                    ));
                }
            }
            Entry::Assistant(r) => reply(r, app.show_thinking, width, tick, &mut out),
            Entry::Advice(from, about, text) => {
                let head = Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD);
                out.push(Line::styled(format!("Codemaster {from} on {about}"), head));
                let r = crate::app::Reply { text: text.clone(), ..Default::default() };
                reply(&r, false, width, tick, &mut out);
            }
        }
    }
    out
}

fn tool_line(t: &ToolLine, width: u16, tick: usize) -> Vec<Line<'static>> {
    let (mark, style, text) = match &t.summary {
        None => (format!("{} ", SPIN[tick % SPIN.len()]), Style::default().fg(ACCENT), t.title.clone()),
        Some(s) if t.error && s.starts_with("$ ") => ("✗ ".to_string(), Style::default().fg(RED), s.clone()),
        Some(s) if t.error => ("✗ ".to_string(), Style::default().fg(RED), format!("{} — {s}", t.title)),
        Some(s) => ("● ".to_string(), Style::default().fg(GREEN), s.clone()),
    };
    let text_style = if t.error { Style::default().fg(RED) } else { dim() };
    let mut v = wrap_prefixed(
        &[Span::styled(text, text_style)],
        width,
        &[Span::styled(mark, style)],
        &[Span::raw("  ")],
        false,
    );
    v.truncate(3);
    v
}

fn reply(r: &Reply, show_thinking: bool, width: u16, tick: usize, out: &mut Vec<Line<'static>>) {
    if !r.thinking.is_empty() || r.in_thinking {
        let secs = r.thought_for().map(|d| d.as_secs_f32()).unwrap_or(0.0);
        let words = r.thinking.split_whitespace().count();
        let head = if r.in_thinking && r.live {
            format!("{} thinking… {words} words", SPIN[tick % SPIN.len()])
        } else {
            format!("thought for {secs:.1} s, {words} words")
        };
        let hint = if show_thinking { "" } else { "  (Ctrl+T shows)" };
        out.push(Line::from(vec![Span::styled(format!("▸ {head}"), dim()), Span::styled(hint, dim())]));
        if show_thinking {
            let s = dim().add_modifier(Modifier::ITALIC);
            for l in r.thinking.trim().split('\n') {
                out.extend(wrap_prefixed(
                    &[Span::styled(l.to_string(), s)],
                    width,
                    &[Span::styled("│ ", dim())],
                    &[Span::styled("│ ", dim())],
                    false,
                ));
            }
        }
    }
    if !r.text.is_empty() {
        out.extend(markdown::render(&r.text, width, Style::default()));
    } else if r.live && r.first_token.is_none() {
        out.push(Line::styled(format!("{} waiting for the model…", SPIN[tick % SPIN.len()]), dim()));
    }
    if !r.live
        && !r.text.is_empty()
        && let (Some(u), Some(t)) = (r.usage, r.tokens_per_second())
    {
        out.push(Line::styled(format!("{} tokens · {t:.1} tok/s", u.completion_tokens), dim()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crimson_agent::AgentEvent;
    use crimson_api::Model;
    use crimson_tools::FileChange;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app, 0)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>().trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_turn_on_screen() {
        let mut a = App::new("http://127.0.0.1:8080".into(), None, Mode::Ask, 1000);
        a.serving = Some(true);
        a.set_models(vec![Model { id: "qwen3".into(), owned_by: None }], false);
        for c in "Fix add".chars() {
            a.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(matches!(a.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), Action::Send(_)));
        let ag = || "lead".to_string();
        a.on_agent(AgentEvent::Reply { agent: ag() });
        a.on_agent(AgentEvent::Thinking { agent: ag(), delta: "subtracts".into() });
        a.on_agent(AgentEvent::ToolStart { agent: ag(), id: "1".into(), title: "edit calc.py (+1 −1)".into() });
        let c = FileChange {
            path: "/p/calc.py".into(),
            rel: "calc.py".into(),
            before: Some("a - b\n".into()),
            after: "a + b\n".into(),
        };
        a.on_agent(AgentEvent::ToolDone {
            agent: ag(),
            id: "1".into(),
            summary: "edited calc.py (+1 −1)".into(),
            error: false,
            change: Some(c),
        });
        a.on_agent(AgentEvent::Reply { agent: ag() });
        a.on_agent(AgentEvent::Text { agent: ag(), delta: "**Fixed** add.".into() });
        a.on_turn_end(&crimson_agent::TurnEnd::Done("Fixed add.".into()));
        let s = screen(&mut a, 70, 16);
        assert!(s.contains("› Fix add"), "{s}");
        assert!(s.contains("▸ thought for"), "{s}");
        assert!(s.contains("● edited calc.py (+1 −1)"), "{s}");
        assert!(s.contains(" Fixed add."), "{s}");
        assert!(s.contains("changed: calc.py +1 −1"), "{s}");
        assert!(s.contains("crimson  ask · qwen3"), "{s}");

        a.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        let s = screen(&mut a, 70, 16);
        assert!(s.contains("-a - b") && s.contains("+a + b"), "{s}");
        a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(a.overlay.is_none());
    }

    #[test]
    fn the_approval_panel_shows_the_command() {
        let mut a = App::new("n".into(), Some("m".into()), Mode::Ask, 1000);
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let effect =
            Effect::Command { command: "cargo test -p x".into(), timeout: std::time::Duration::from_secs(120) };
        a.on_agent(AgentEvent::Approval(crimson_agent::ApprovalRequest {
            agent: "lead".into(),
            title: "$ cargo test -p x".into(),
            effect,
            why: None,
            reply: tx,
        }));
        let s = screen(&mut a, 90, 20);
        assert!(s.contains("Allow? $ cargo test -p x"), "{s}");
        assert!(s.contains("always allow `cargo test`"), "{s}");
    }

    #[test]
    fn long_input_wraps_and_the_cursor_follows() {
        let mut a = App::new("n".into(), Some("m".into()), Mode::Ask, 1000);
        for c in "x".repeat(130).chars() {
            a.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let mut t = Terminal::new(TestBackend::new(42, 10)).unwrap();
        t.draw(|f| draw(f, &mut a, 0)).unwrap();
        let c = t.get_cursor_position().unwrap();
        assert_eq!((c.x, c.y), (2 + 10, 9));
    }
}
