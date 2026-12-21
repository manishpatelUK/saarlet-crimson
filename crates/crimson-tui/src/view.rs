//! Drawing: the transcript, the status line and the input box.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Entry, Reply};
use crate::markdown::{self, ACCENT, wrap, wrap_prefixed};

const SPIN: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

/// Draws the whole screen. `tick` animates the spinner.
pub fn draw(f: &mut Frame, app: &mut App, tick: usize) {
    let area = f.area();
    let width = area.width.saturating_sub(2).max(10);
    let (input_lines, cursor) = input_rows(app, width);
    let input_h = (input_lines.len() as u16).clamp(1, 8);
    let [body, status, rule, input] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(input_h),
    ])
    .areas(area);

    // Transcript, bottom-aligned, scrolled up by `app.scroll` rows.
    let lines = transcript(app, width, tick);
    let h = body.height as usize;
    app.page = h;
    let max_scroll = lines.len().saturating_sub(h);
    app.scroll = app.scroll.min(max_scroll);
    let end = lines.len() - app.scroll;
    let start = end.saturating_sub(h);
    let shown: Vec<Line> = lines[start..end].to_vec();
    let pad = h.saturating_sub(shown.len()) as u16;
    let inner = Rect { x: body.x + 1, y: body.y + pad, width, height: body.height - pad };
    f.render_widget(Paragraph::new(shown), inner);

    f.render_widget(Paragraph::new(status_line(app, tick, area.width)), status);
    f.render_widget(
        Paragraph::new(Line::styled("─".repeat(area.width as usize), Style::default().add_modifier(Modifier::DIM))),
        rule,
    );

    // Input: keep the cursor's row in view.
    let (crow, ccol) = cursor;
    let first = (crow + 1).saturating_sub(input_h as usize);
    let rows: Vec<Line> = input_lines.into_iter().skip(first).take(input_h as usize).collect();
    f.render_widget(Paragraph::new(rows), input);
    f.set_cursor_position(Position { x: input.x + ccol as u16, y: input.y + (crow - first) as u16 });
}

/// The input box's rows (prompt mark included) and the cursor's (row, column).
fn input_rows(app: &App, width: u16) -> (Vec<Line<'static>>, (usize, usize)) {
    let mark = Style::default().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut rows = Vec::new();
    let mut cursor = (0, 2);
    let mut offset = 0;
    for (i, line) in app.input.split('\n').enumerate() {
        let prefix = if i == 0 { Span::styled("› ", mark) } else { Span::raw("  ") };
        // Character wrapping so the cursor maps exactly.
        let w = (width as usize).max(4);
        let mut row = String::new();
        let mut row_w = 0;
        let mut pieces: Vec<(usize, String)> = Vec::new(); // (start byte in line, text)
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
                let col = app.input[abs..app.cursor].width();
                cursor = (base + k, 2 + col);
            }
        }
        offset += line.len() + 1;
    }
    if app.input.is_empty() {
        let hint = if app.model.is_some() { "Ask anything · /help" } else { "/model to pick a model · /help" };
        rows[0] = Line::from(vec![
            Span::styled("› ", mark),
            Span::styled(hint, Style::default().add_modifier(Modifier::DIM)),
        ]);
        cursor = (0, 2);
    }
    (rows, cursor)
}

fn status_line(app: &App, tick: usize, width: u16) -> Line<'static> {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let mut left = vec![Span::styled(" crimson ", Style::default().fg(Color::Black).bg(ACCENT))];
    left.push(Span::raw(" "));
    match &app.model {
        Some(m) => left.push(Span::styled(m.clone(), Style::default().add_modifier(Modifier::BOLD))),
        None => left.push(Span::styled("no model", dim)),
    }
    left.push(Span::styled(format!(" · {}", app.node), dim));
    match app.serving {
        Some(false) => left.push(Span::styled(" · not serving", Style::default().fg(Color::Yellow))),
        None => left.push(Span::styled(" · connecting…", dim)),
        _ => {}
    }
    if let Some(Entry::Assistant(r)) = app.entries.last()
        && r.live
    {
        let state = if r.first_token.is_none() {
            "waiting".to_string()
        } else if r.in_thinking {
            "thinking".to_string()
        } else {
            "writing".to_string()
        };
        left.push(Span::styled(format!(" · {} {state}", SPIN[tick % SPIN.len()]), Style::default().fg(ACCENT)));
    }
    let right = if app.live() {
        "Esc stop · Ctrl+T thinking "
    } else if app.scroll > 0 {
        "scrolled · PgDn "
    } else {
        "/help "
    };
    let used: usize = left.iter().map(|s| s.content.width()).sum();
    let pad = (width as usize).saturating_sub(used + right.width());
    left.push(Span::raw(" ".repeat(pad)));
    left.push(Span::styled(right, dim));
    Line::from(left)
}

/// Every transcript row at this width.
pub fn transcript(app: &App, width: u16, tick: usize) -> Vec<Line<'static>> {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let mut out: Vec<Line<'static>> = Vec::new();
    for e in &app.entries {
        if !out.is_empty() {
            out.push(Line::raw(""));
        }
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
                    out.extend(wrap(&[Span::styled(l.to_string(), dim)], width));
                }
            }
            Entry::Error(t) => {
                let red = Style::default().fg(Color::Red);
                out.extend(wrap_prefixed(
                    &[Span::styled(t.clone(), red)],
                    width,
                    &[Span::styled("✗ ", red)],
                    &[Span::raw("  ")],
                    false,
                ));
            }
            Entry::Assistant(r) => reply(r, app.show_thinking, width, tick, &mut out),
        }
    }
    out
}

fn reply(r: &Reply, show_thinking: bool, width: u16, tick: usize, out: &mut Vec<Line<'static>>) {
    let dim = Style::default().add_modifier(Modifier::DIM);
    if !r.thinking.is_empty() || r.in_thinking {
        let secs = r.thought_for().map(|d| d.as_secs_f32()).unwrap_or(0.0);
        let words = r.thinking.split_whitespace().count();
        let head = if r.in_thinking && r.live {
            format!("{} thinking… {words} words", SPIN[tick % SPIN.len()])
        } else {
            format!("thought for {secs:.1} s, {words} words")
        };
        let hint = if show_thinking { "" } else { "  (Ctrl+T shows)" };
        out.push(Line::from(vec![Span::styled(format!("▸ {head}"), dim), Span::styled(hint, dim)]));
        if show_thinking {
            let s = dim.add_modifier(Modifier::ITALIC);
            for l in r.thinking.trim().split('\n') {
                out.extend(wrap_prefixed(
                    &[Span::styled(l.to_string(), s)],
                    width,
                    &[Span::styled("│ ", dim)],
                    &[Span::styled("│ ", dim)],
                    false,
                ));
            }
        }
    }
    if !r.text.is_empty() {
        out.extend(markdown::render(&r.text, width, Style::default()));
    } else if r.live && r.first_token.is_none() {
        out.push(Line::styled(format!("{} waiting for the model…", SPIN[tick % SPIN.len()]), dim));
    }
    if let Some(e) = &r.error {
        let red = Style::default().fg(Color::Red);
        out.extend(wrap_prefixed(
            &[Span::styled(e.clone(), red)],
            width,
            &[Span::styled("✗ ", red)],
            &[Span::raw("  ")],
            false,
        ));
    }
    if !r.live {
        let mut facts = Vec::new();
        if let Some(u) = r.usage {
            facts.push(format!("{} tokens", u.completion_tokens));
        }
        if let Some(t) = r.tokens_per_second() {
            facts.push(format!("{t:.1} tok/s"));
        }
        if r.stopped {
            facts.push("stopped".into());
        }
        if r.finish.as_deref() == Some("length") {
            facts.push("cut off at the length limit".into());
        }
        if !facts.is_empty() {
            out.push(Line::styled(facts.join(" · "), dim));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crimson_api::{ChatEvent, Model, Usage};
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
    fn a_conversation_on_screen() {
        let mut a = App::new("http://127.0.0.1:8080".into(), None);
        a.serving = Some(true);
        a.set_models(vec![Model { id: "qwen3".into(), owned_by: None }], false);
        for c in "Name a colour".chars() {
            a.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(matches!(a.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), Action::Send(_)));
        a.on_chat(ChatEvent::Delta("<think>red is common</think>**Red**.".into()));
        a.on_chat(ChatEvent::Usage(Usage { prompt_tokens: 9, completion_tokens: 12 }));
        a.on_end(None, false);
        let s = screen(&mut a, 60, 12);
        assert!(s.contains("Using qwen3, the only model the node serves."), "{s}");
        assert!(s.contains("› Name a colour"), "{s}");
        assert!(s.contains("▸ thought for"), "{s}");
        assert!(!s.contains("red is common"), "{s}");
        assert!(s.contains(" Red."), "{s}");
        assert!(s.contains("12 tokens"), "{s}");
        assert!(s.contains("crimson  qwen3 · http://127.0.0.1:8080"), "{s}");

        a.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
        let s = screen(&mut a, 60, 12);
        assert!(s.contains("│ red is common"), "{s}");
    }

    #[test]
    fn long_input_wraps_and_the_cursor_follows() {
        let mut a = App::new("n".into(), Some("m".into()));
        for c in "x".repeat(130).chars() {
            a.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let mut t = Terminal::new(TestBackend::new(42, 10)).unwrap();
        t.draw(|f| draw(f, &mut a, 0)).unwrap();
        // 40 columns of text per row: 130 characters fill 4 rows, the cursor after the last.
        let c = t.get_cursor_position().unwrap();
        assert_eq!((c.x, c.y), (2 + 10, 9));
    }
}
