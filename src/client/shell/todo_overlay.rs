use super::super::todos::TodoAction;
use super::*;

pub(super) fn render(
    buffer: &mut Buffer,
    todo: &ClientTodoOverlay,
    snapshot: &ClientShellSnapshot,
    palette: &Palette,
) -> Option<OverlayRender> {
    let Some(outer) = popup(buffer.area, 72, 20) else {
        return Some(OverlayRender::default());
    };
    let inner = panel(buffer, outer, palette.accent, palette.panel_bg)?;
    let mut hits = TodoHits {
        area: outer,
        ..TodoHits::default()
    };
    let base = Style::default().fg(palette.text).bg(palette.panel_bg);
    let muted = base.fg(palette.overlay1);
    put_text(
        buffer,
        outer.x + 2,
        outer.y,
        outer.width.saturating_sub(4),
        " To-do list ",
        base.fg(palette.accent).add_modifier(Modifier::BOLD),
    );
    if inner.height < 6 {
        return Some(OverlayRender {
            area: outer,
            todo: hits,
            ..OverlayRender::default()
        });
    }
    put_text(buffer, inner.x, inner.y, inner.width, &todo.folder, muted);
    let footer = inner.bottom() - 2;
    let content_top = inner.y + 2;
    let content_end = footer - u16::from(todo.error.is_some());
    let cursor;
    if let Some(draft) = todo.draft.as_ref() {
        let input = Rect::new(inner.x, content_top, inner.width, 1);
        let style = base.bg(palette.surface0);
        buffer.set_style(input, style);
        cursor = text_editor::render(buffer, input, draft, style);
        buttons(
            buffer,
            &mut hits,
            inner,
            footer,
            &[TodoAction::Save, TodoAction::Close],
            todo,
            palette,
        );
    } else {
        cursor = None;
        let height = usize::from(content_end.saturating_sub(content_top));
        if todo.items.is_empty() {
            put_text(
                buffer,
                inner.x,
                content_top,
                inner.width,
                "No to-do items",
                muted,
            );
        }
        let first = todo.selected.saturating_sub(height.saturating_sub(1));
        for (offset, item) in todo.items.iter().skip(first).take(height).enumerate() {
            let index = first + offset;
            let area = Rect::new(inner.x, content_top + offset as u16, inner.width, 1);
            let style = if index == todo.selected {
                base.fg(palette.accent_foreground()).bg(palette.accent)
            } else {
                base
            };
            let badge = match item.pane.as_ref() {
                Some(pane) if pane.available_in(snapshot) => "  pane ",
                Some(_) => "  pane unavailable ",
                None => "",
            };
            let badge_width = display_width(badge).min(area.width / 2);
            buffer.set_style(area, style);
            put_text(
                buffer,
                area.x,
                area.y,
                area.width - badge_width,
                &item.text,
                style,
            );
            put_text(
                buffer,
                area.right() - badge_width,
                area.y,
                badge_width,
                badge,
                style,
            );
            hits.actions.push((area, TodoAction::Select(index)));
        }
        buttons(
            buffer,
            &mut hits,
            inner,
            footer,
            &[TodoAction::Add, TodoAction::Delete, TodoAction::Close],
            todo,
            palette,
        );
        if !todo.items.is_empty() {
            buttons(
                buffer,
                &mut hits,
                inner,
                footer + 1,
                &[TodoAction::Link, TodoAction::Go],
                todo,
                palette,
            );
        }
    }
    if let Some(error) = todo.error.as_deref() {
        put_text(
            buffer,
            inner.x,
            footer - 1,
            inner.width,
            error,
            base.fg(palette.red),
        );
    }
    Some(OverlayRender {
        area: outer,
        todo: hits,
        cursor,
        ..OverlayRender::default()
    })
}

fn buttons(
    buffer: &mut Buffer,
    hits: &mut TodoHits,
    inner: Rect,
    y: u16,
    actions: &[TodoAction],
    todo: &ClientTodoOverlay,
    palette: &Palette,
) {
    let mut x = inner.x;
    for &action in actions {
        let label = todo.action_label(action);
        let width = (display_width(label) + 2).min(inner.right().saturating_sub(x));
        if width < display_width(label) {
            break;
        }
        let area = Rect::new(x, y, width, 1);
        let style = Style::default().fg(palette.text).bg(palette.surface0);
        button(buffer, area, label, style);
        hits.actions.push((area, action));
        x += width + 1;
    }
}
