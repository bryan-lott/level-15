//! Thin drawing code: reads `App`, draws widgets. No logic worth testing lives here.
use crate::state::{App, Focus};
use ratatui::{prelude::*, widgets::*};

pub fn draw(f: &mut Frame, app: &App) {
    let rows = Layout::new(
        Direction::Vertical,
        [Constraint::Min(3), Constraint::Length(1)],
    )
    .split(f.size());
    let cols = Layout::new(
        Direction::Horizontal,
        [Constraint::Percentage(30), Constraint::Percentage(70)],
    )
    .split(rows[0]);

    // Left: search box + list.
    let left = Layout::new(
        Direction::Vertical,
        [Constraint::Length(3), Constraint::Min(1)],
    )
    .split(cols[0]);
    let searching = app.focus == Focus::Search;
    f.render_widget(
        Paragraph::new(app.list.query.as_str()).block(
            Block::default()
                .borders(Borders::ALL)
                .title("/search")
                .border_style(focus_style(searching)),
        ),
        left[0],
    );
    let items: Vec<ListItem> = app
        .list
        .hits
        .iter()
        .map(|h| ListItem::new(h.title.as_str()))
        .collect();
    let mut ls = ListState::default().with_selected(Some(app.list.selected));
    f.render_stateful_widget(
        List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("cards")
                    .border_style(focus_style(app.focus == Focus::List)),
            )
            .highlight_style(Style::new().reversed()),
        left[1],
        &mut ls,
    );

    // Right: editor + backlinks.
    let right = Layout::new(
        Direction::Vertical,
        [Constraint::Min(3), Constraint::Length(6)],
    )
    .split(cols[1]);
    let editing = app.focus == Focus::Editor;
    match &app.editor {
        Some(ed) => {
            let area = right[0];
            let titling = app.focus == Focus::Title;
            let title = if titling {
                format!("{}_ (Enter: done)", ed.title)
            } else {
                format!("{} (Ctrl-T edit title)", ed.title)
            };
            let block = Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(focus_style(editing || titling));
            let inner = block.inner(area);
            let (line, col) = ed.line_col();
            // Scroll so the cursor line stays visible.
            let top = (line + 1).saturating_sub(inner.height as usize);
            f.render_widget(
                Paragraph::new(ed.body())
                    .block(block)
                    .scroll((top as u16, 0)),
                area,
            );
            if editing {
                f.set_cursor(
                    inner.x + (col as u16).min(inner.width.saturating_sub(1)),
                    inner.y + (line - top) as u16,
                );
            }
        }
        None => f.render_widget(
            Paragraph::new("Enter opens a card, Ctrl-N creates one.")
                .block(Block::default().borders(Borders::ALL).title("editor")),
            right[0],
        ),
    }
    let links: Vec<ListItem> = app
        .backlinks
        .iter()
        .map(|(id, t)| {
            ListItem::new(if t.is_empty() {
                id.as_str()
            } else {
                t.as_str()
            })
        })
        .collect();
    f.render_widget(
        List::new(links).block(Block::default().borders(Borders::ALL).title("backlinks")),
        right[1],
    );

    let help = "/ search  Enter open  Esc back  Ctrl-N new  Ctrl-T title  Ctrl-Q quit";
    let text = if app.status.is_empty() {
        help.to_string()
    } else {
        format!("{}  |  {help}", app.status)
    };
    f.render_widget(Paragraph::new(text).style(Style::new().dim()), rows[1]);
}

fn focus_style(on: bool) -> Style {
    if on {
        Style::new().fg(Color::Yellow)
    } else {
        Style::new()
    }
}
