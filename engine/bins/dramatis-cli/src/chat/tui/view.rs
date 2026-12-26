//! Cell-based layout. The frame is rebuilt on input, resize or a stream
//! update. Neither background tasks nor the editor write to the terminal.
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::super::session::panel::{Action, Bubble, Row};
use super::editor::clean;
use super::state::{Mode, State, Tap};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn ctrl(key: char) -> Tap {
    Tap::Shortcut(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL))
}

struct Palette {
    base: Style,
    panel: Style,
    field: Style,
    muted: Style,
    accent: Style,
    selected: Style,
    own: Style,
    other: Style,
    warn: Style,
}

fn bold(s: Style) -> Style {
    s.add_modifier(Modifier::BOLD)
}

impl Palette {
    fn new(light: bool, color: bool) -> Self {
        // Desktop surface and text pairs from the host's theme.
        let rgb = |n: u32| Color::Rgb((n >> 16) as u8, (n >> 8) as u8, n as u8);
        let tone = |dark, day| {
            if color {
                rgb(if light { day } else { dark })
            } else {
                Color::Reset
            }
        };
        let ink = Style::default().fg(tone(0xf2f4f5, 0x1a2229));
        let other = ink.bg(tone(0x2d3439, 0xffffff));
        Self {
            base: ink.bg(tone(0x18191d, 0xe5ebef)),
            panel: ink.bg(tone(0x282d31, 0xffffff)),
            field: ink.bg(tone(0x3c434b, 0xf2f5f7)),
            muted: Style::default().fg(tone(0xadb5bf, 0x566570)),
            accent: bold(Style::default().fg(tone(0x3ee2cc, 0x0b6f66))),
            selected: if color {
                Style::default().fg(Color::White).bg(rgb(0x00796b))
            } else {
                ink.add_modifier(Modifier::REVERSED)
            },
            own: ink.bg(tone(0x17524c, 0xd4f0e5)),
            other,
            warn: bold(Style::default().fg(tone(0xf0b36a, 0xa3261b))),
        }
    }
}

fn clipped(text: &str, width: usize) -> String {
    let text = clean(text).replace('\n', " ");
    if text.width() <= width {
        return text;
    }
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        used += g.width();
        if used >= width {
            break;
        }
        out.push_str(g);
    }
    if width > 0 {
        out.push('…');
    }
    out
}

fn fill(f: &mut Frame, r: Rect, s: Style) {
    f.render_widget(Clear, r);
    f.render_widget(Block::default().style(s), r);
}

fn put(f: &mut Frame, r: Rect, y: u16, text: &str, s: Style) {
    if y < r.height {
        f.render_widget(
            Line::styled(clipped(text, r.width.into()), s),
            Rect::new(r.x, r.y + y, r.width, 1),
        );
    }
}

fn inset(r: Rect, n: u16) -> Rect {
    Rect::new(r.x + n, r.y, r.width.saturating_sub(n * 2), r.height)
}

fn center(f: &mut Frame, r: Rect, y: u16, text: &str, s: Style) {
    if y < r.height {
        f.render_widget(
            Line::styled(clipped(text, r.width.into()), s).centered(),
            Rect::new(r.x, r.y + y, r.width, 1),
        );
    }
}

fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in clean(text).split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for word in line.split_word_bounds() {
            let w = word.width();
            if used > 0 && used + w > width && w <= width {
                rows.push(std::mem::take(&mut row));
                used = 0;
                if word.trim().is_empty() {
                    continue;
                }
            }
            for g in word.graphemes(true) {
                if used + g.width() > width {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                row.push_str(g);
                used += g.width();
            }
        }
        rows.push(row);
    }
    rows
}

fn bubble(lines: &mut Vec<Line<'static>>, b: &Bubble, p: &Palette, width: usize) {
    if b.service {
        for (_, text) in &b.lines {
            lines.extend(
                wrapped(text, width)
                    .into_iter()
                    .map(|s| Line::styled(s, p.muted).centered()),
            );
        }
        return;
    }
    let max = (width * 4 / 5).min(84);
    let mut rows = Vec::new();
    let bg = if b.own { p.own } else { p.other };
    let subtle = bg.patch(p.muted);
    for text in &b.context {
        rows.extend(wrapped(text, max).into_iter().map(|s| (s, subtle)));
    }
    for (scene, text) in &b.lines {
        let style = if *scene {
            subtle.add_modifier(Modifier::ITALIC)
        } else {
            bg
        };
        rows.extend(wrapped(text, max).into_iter().map(|s| (s, style)));
    }
    if let Some(s) = &b.sources {
        rows.push((clipped(s, max), subtle));
    }
    let size = rows
        .iter()
        .map(|(s, _)| s.width())
        .max()
        .unwrap_or(0)
        .max(6);
    let time = b.at.get(11..16).unwrap_or_default();
    let align = |l: Line<'static>| if b.own { l.right_aligned() } else { l };
    lines.push(align(Line::from(vec![
        Span::styled(clipped(&b.author, max.saturating_sub(6)), p.accent),
        Span::styled(format!("  {time} "), p.muted),
    ])));
    for (s, style) in rows {
        let padding = " ".repeat(size.saturating_sub(s.width()) + 1);
        lines.push(align(Line::from(Span::styled(
            format!(" {s}{padding}"),
            style,
        ))));
    }
    lines.push(Line::default());
}

fn welcome(f: &mut Frame, r: Rect, a: &mut State, p: &Palette) {
    let top = r.height.saturating_sub(10) / 2;
    center(
        f,
        r,
        top,
        &format!("◆  Dramatis  {}", env!("CARGO_PKG_VERSION")),
        p.accent,
    );
    let title = if a.panel.library {
        a.label("library.search", "Search the archive", "搜索资料库")
    } else {
        a.label("tui.welcome", "Choose a conversation", "选择一个会话")
    };
    center(f, r, top + 2, &title, bold(p.base));
    let x = r.x + r.width.saturating_sub(22) / 2;
    for (i, (key, text)) in [
        ("Ctrl B", a.label("nav.chats", "Chats", "会话")),
        ("Ctrl P", a.label("nav.roster", "People", "人物")),
        ("Ctrl F", a.label("nav.library", "Library", "资料库")),
        (
            "Ctrl K",
            a.label("tui.actions", "Quick actions", "快捷操作"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let y = top + 4 + i as u16;
        a.targets
            .push((Rect::new(x, r.y + y, 22, 1), ctrl(['b', 'p', 'f', 'k'][i])));
        put(f, Rect::new(x, r.y, 7, r.height), y, key, p.accent);
        put(
            f,
            Rect::new(x + 9, r.y, r.right().saturating_sub(x + 9), r.height),
            y,
            &text,
            p.muted,
        );
    }
}

fn timeline(f: &mut Frame, r: Rect, a: &mut State, p: &Palette) {
    let width = r.width as usize;
    let mut lines = Vec::new();
    let result = wrapped(&a.result, width);
    let sheet = !a.busy && (result.len() > 2 || a.panel.picking);
    a.sheet = sheet;
    if !sheet {
        let mut day = "";
        for b in &a.panel.history {
            let date = b.at.get(..10).unwrap_or_default();
            if date != day {
                lines.push(Line::styled(date.to_owned(), p.muted).centered());
                day = date;
            }
            bubble(&mut lines, b, p, width);
        }
    }
    if a.busy {
        for s in wrapped(&a.stream, width) {
            lines.push(Line::styled(s, p.accent));
        }
    } else if !a.result.is_empty() {
        for s in result {
            let style = if s.starts_with('/') {
                p.accent
            } else if sheet {
                p.base
            } else {
                p.muted
            };
            lines.push(Line::styled(s, style));
        }
    }
    let h = r.height as usize;
    a.page = h.saturating_sub(2).max(1);
    a.limit = lines.len().saturating_sub(h);
    a.offset = a.offset.min(a.limit);
    if !sheet && !a.busy && a.panel.current.is_none() && lines.len() + 9 <= h {
        welcome(f, r, a, p);
    } else if lines.is_empty() {
        center(
            f,
            r,
            r.height / 2,
            &a.names.text("cli.history.none"),
            p.muted,
        );
    }
    let start = if sheet && !a.result.is_empty() {
        a.offset
    } else {
        a.limit - a.offset
    };
    let gap = if sheet {
        0
    } else {
        h.saturating_sub(lines.len())
    };
    for (i, line) in lines.into_iter().skip(start).take(h).enumerate() {
        f.render_widget(line, Rect::new(r.x, r.y + (gap + i) as u16, r.width, 1));
    }
    if a.limit > 0 && h > 0 {
        let y = (h - 1) * start / a.limit;
        put(
            f,
            Rect::new(r.right(), r.y, 1, r.height),
            y as u16,
            "┃",
            p.accent,
        );
    }
}

fn rows(
    f: &mut Frame,
    r: Rect,
    a: &State,
    p: &Palette,
    items: &[&Row],
    index: Option<usize>,
) -> Vec<(Rect, Tap)> {
    let mut targets = Vec::new();
    let stride = if r.height >= 10 { 2 } else { 1 };
    let count = (r.height / stride) as usize;
    let start = index
        .unwrap_or(0)
        .saturating_sub(count / 2)
        .min(items.len().saturating_sub(count));
    for (i, row) in items.iter().skip(start).take(count).enumerate() {
        let line = Rect::new(r.x, r.y + i as u16 * stride, r.width, stride);
        let selected = index == Some(i + start);
        targets.push((
            line,
            if a.menu.is_some() {
                Tap::Select(i + start)
            } else {
                Tap::Open(row.action.clone())
            },
        ));
        let bg = if selected { p.selected } else { p.panel };
        fill(f, line, bg);
        let badge = if row.unread > 0 {
            format!(" {} ", row.unread)
        } else if a.has_draft(row) {
            " ✎ ".to_owned()
        } else {
            String::new()
        };
        let n = badge.width() as u16;
        let title = Rect::new(line.x + 3, line.y, line.width.saturating_sub(4 + n), 1);
        let icon = match row.action {
            _ if selected => " ›",
            Action::Read(_) | Action::Match(..) => " ·",
            Action::Person(_) | Action::Profile(_) => " ○",
            _ if row.unread > 0 => " ●",
            _ => "  ",
        };
        put(f, line, 0, icon, if selected { bold(bg) } else { p.accent });
        put(f, title, 0, &row.title, bold(bg));
        if n > 0 {
            put(
                f,
                Rect::new(line.right() - n, line.y, n, 1),
                0,
                &badge,
                if selected { bold(bg) } else { p.accent },
            );
        }
        if stride == 2 {
            put(
                f,
                Rect::new(title.x, line.y + 1, line.width - 4, 1),
                0,
                &row.detail,
                if selected { bg } else { p.muted },
            );
        }
    }
    targets
}

fn sidebar(f: &mut Frame, r: Rect, a: &mut State, p: &Palette) {
    fill(f, r, p.panel);
    let label = if a.panel.picking {
        a.label("settings.page.saves", "Saves", "存档")
    } else {
        a.label("nav.chats", "Chats", "会话")
    };
    put(
        f,
        inset(r, 2),
        0,
        &format!("{}  ·  {}", label, a.panel.chats.len()),
        bold(p.panel),
    );
    let list = Rect::new(r.x, r.y + 2, r.width, r.height - 3);
    let items: Vec<_> = a.panel.chats.iter().collect();
    let index = items.iter().position(
        |row| matches!(&row.action,Action::Open(id) if Some(id)==a.panel.current.as_ref()),
    );
    let targets = rows(f, list, a, p, &items, index);
    a.targets.extend(targets);
    a.targets
        .push((Rect::new(r.x, r.bottom() - 1, r.width, 1), ctrl('b')));
    put(
        f,
        inset(r, 2),
        r.height - 1,
        &format!("Ctrl B  {}", a.label("chatlist.search", "Search", "搜索")),
        p.accent,
    );
}

fn menu(f: &mut Frame, a: &mut State, p: &Palette) {
    let Some(m) = &a.menu else { return };
    let area = f.area();
    let width = area.width.saturating_sub(2).min(74);
    let height = area.height.saturating_sub(2).min(24);
    let r = Rect::new(
        (area.width - width) / 2,
        (area.height - height) / 2,
        width,
        height,
    );
    a.targets.clear();
    a.targets.push((area, Tap::Close));
    a.targets.push((r, Tap::Ignore));
    // Obscure the old timeline behind the selector, even in monochrome.
    fill(f, area, p.base);
    fill(f, r, p.panel);
    let title = match m.mode {
        Mode::Chats if a.panel.picking => a.label("settings.page.saves", "Saves", "存档"),
        Mode::Chats => a.label("nav.chats", "Chats", "会话"),
        Mode::People => a.label("nav.roster", "People", "人物"),
        Mode::Actions => a.label("tui.actions", "Quick actions", "快捷操作"),
        Mode::Library => a.label("nav.library", "Library", "资料库"),
        Mode::Messages => a.label("chatlist.search.messages", "Messages", "消息"),
        Mode::Recent => a.label("tui.recent", "Recent messages", "最近的消息"),
    };
    let items = m.visible();
    let count = if items.is_empty() {
        "".into()
    } else {
        format!("   {} / {}", m.index + 1, items.len())
    };
    put(f, inset(r, 2), 0, &format!("{title}{count}"), p.accent);
    let search = Rect::new(r.x + 1, r.y + 1, width - 2, 1);
    fill(f, search, p.field);
    put(f, search, 0, " /", p.accent);
    let (query, x, y) = m.query.layout((width - 7).into());
    let field = Rect::new(search.x + 3, search.y, width - 7, 1);
    if m.query.text.is_empty() {
        put(
            f,
            field,
            0,
            &a.label("chatlist.search", "Search", "搜索"),
            p.muted,
        );
    } else {
        put(f, field, 0, query[y], p.field);
    }
    let list = Rect::new(r.x, r.y + 3, width, height - 4);
    if items.is_empty() {
        let hint = if m.mode.search() && !m.submitted {
            a.label("tui.search", "Enter to search", "按 Enter 搜索")
        } else {
            a.label("library.results.empty", "Nothing found.", "没有找到结果")
        };
        center(f, list, list.height / 2, &hint, p.muted);
    }
    let targets = rows(f, list, a, p, &items, Some(m.index));
    a.targets.extend(targets);
    let help = match m.mode {
        Mode::Recent if a.panel.favorites => a.label(
            "tui.reply.only",
            "Enter Reply   Esc",
            "Enter 引用回复   Esc",
        ),
        Mode::Recent if a.panel.library => a.label(
            "tui.keep.only",
            "Ctrl S Save to favorites   Esc",
            "Ctrl S 收藏   Esc",
        ),
        Mode::Recent => a.label(
            "tui.reply.keys",
            "Enter Reply   Ctrl S Save to favorites   Esc",
            "Enter 引用回复   Ctrl S 收藏   Esc",
        ),
        Mode::People => a.label(
            "tui.roster.keys",
            "Enter Open   Alt Enter Profile   Tab Chats   Esc",
            "Enter 打开   Alt Enter 资料   Tab 会话   Esc",
        ),
        Mode::Library | Mode::Messages => a.label(
            "tui.search.keys",
            "Enter Open   Tab Library / Messages   Esc",
            "Enter 打开   Tab 资料库 / 消息   Esc",
        ),
        _ => a.label(
            "tui.open.keys",
            "↑↓ Select   Enter Open   Esc",
            "↑↓ 选择   Enter 打开   Esc",
        ),
    };
    put(f, inset(r, 2), height - 1, &help, p.accent);
    f.set_cursor_position(Position::new(field.x + x as u16, field.y));
}

pub fn password(f: &mut Frame, prompt: &str) {
    let r = f.area();
    let style = Style::default();
    let lines = wrapped(prompt, usize::from(r.width).max(2));
    let y = r.height.saturating_sub(lines.len() as u16 + 3) / 2;
    center(f, r, y, "◆  Dramatis", bold(style));
    for (i, s) in lines.iter().enumerate() {
        center(f, r, y + 2 + i as u16, s, style);
    }
}

pub fn draw(f: &mut Frame, a: &mut State) {
    a.targets.clear();
    let p = Palette::new(a.light, a.color);
    let screen = f.area();
    let (w, h) = (screen.width, screen.height);
    fill(f, screen, p.base);
    a.collapsed = w < 28 || h < 9;
    if a.collapsed {
        put(f, screen, 0, "Dramatis · 28×9 · Ctrl D", p.accent);
        return;
    }
    let side = if w >= 80 { (w / 4).clamp(25, 36) } else { 0 };
    let head = Rect::new(0, 0, w, 1);
    fill(f, head, p.panel);
    put(f, inset(head, 1), 0, "◆ Dramatis", p.accent);
    let status = [
        a.panel
            .library
            .then(|| a.label("nav.library", "Library", "资料库")),
        a.panel.away.then(|| a.names.text("cli.prompt.away")),
        (!a.panel.save.is_empty()).then(|| a.panel.save.clone()),
        Some(a.panel.user.clone()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("  ·  ");
    let status = clipped(&status, (w - 15) as usize);
    let left = w - status.width() as u16 - 2;
    if left > 22 {
        put(f, Rect::new(14, 0, left - 16, 1), 0, &a.corpus, p.muted);
    }
    put(f, Rect::new(left, 0, w - left, 1), 0, &status, p.muted);
    if side > 0 {
        sidebar(f, Rect::new(0, 1, side, h - 2), a, &p);
    }
    let main = Rect::new(side + 1, 1, w - side - 2, h - 2);
    let edit_width = main.width - 5;
    let (input, x, y) = a.editor().layout(edit_width.into());
    let input_h = input.len().min(5).min((h / 3) as usize) as u16;
    let field = Rect::new(main.x, h - 2 - input_h, main.width, input_h);
    let first = (y + 1).saturating_sub(input_h as usize);
    fill(f, field, p.field);
    put(f, field, 0, " ›", p.accent);
    let edit = Rect::new(field.x + 3, field.y, edit_width, input_h);
    if a.editor().text.is_empty() {
        let hint = if a.panel.question.is_some() {
            "y / n".into()
        } else if a.panel.picking {
            a.names.text("cli.prompt.save")
        } else if a.panel.favorites {
            a.label("composer.note", "Write a note…", "写笔记…")
        } else if a.panel.library {
            a.label(
                "tui.query",
                "Type to search  ·  Enter   / commands",
                "输入关键词并按 Enter 搜索   ·   / 命令",
            )
        } else if a.panel.current.is_none() {
            a.label(
                "tui.placeholder",
                "/ command   ·   Ctrl F search",
                "/ 输入命令   ·   Ctrl F 检索",
            )
        } else {
            a.label("composer.placeholder", "Say something…", "输入消息…")
        };
        put(f, edit, 0, &hint, p.muted);
    } else {
        for (i, line) in input.iter().skip(first).take(input_h.into()).enumerate() {
            put(f, edit, i as u16, line, p.field);
        }
    }
    let title = if a.panel.picking {
        a.label("settings.page.saves", "Saves", "存档")
    } else if a.panel.current.is_none() {
        String::new()
    } else {
        a.panel.title.clone()
    };
    let heading = if a.busy {
        format!("◌  {title}   ·   Ctrl C")
    } else if a.offset > 0 || !a.result.is_empty() && a.result.lines().count() > 2 {
        format!("{title}   ·   PgUp / PgDn   ·   Esc")
    } else {
        title
    };
    put(
        f,
        inset(main, 1),
        0,
        &heading,
        if a.busy { p.accent } else { bold(p.base) },
    );
    let mut body = Rect::new(main.x + 1, 2, main.width - 2, field.y - 3);
    if let Some(question) = &a.panel.question {
        let lines = wrapped(question, body.width.into());
        let n = lines.len().min(body.height as usize);
        body.height -= n as u16;
        for (i, line) in lines.iter().take(n).enumerate() {
            put(
                f,
                Rect::new(body.x, body.bottom() + i as u16, body.width, 1),
                0,
                line,
                p.warn,
            );
        }
    }
    if let Some(quote) = a.quote()
        && a.panel.question.is_none()
    {
        body.height = body.height.saturating_sub(1);
        put(
            f,
            Rect::new(body.x, body.bottom(), body.width, 1),
            0,
            &format!("↳  {quote}"),
            p.accent,
        );
    }
    timeline(f, body, a, &p);
    let footer = Rect::new(0, h - 1, w, 1);
    fill(f, footer, p.panel);
    if a.busy {
        put(
            f,
            inset(footer, 2),
            0,
            &a.label("tui.stop", "Ctrl C  Cancel", "Ctrl C  取消"),
            p.warn,
        );
    } else if a.panel.picking || a.panel.question.is_some() {
        let keys = if a.panel.question.is_some() {
            a.label(
                "tui.confirm",
                "Enter Confirm    Esc Cancel",
                "Enter 确认    Esc 取消",
            )
        } else {
            a.label(
                "tui.pick",
                "Enter Open    ^B Saves    ^D Exit",
                "Enter 打开    ^B 存档    ^D 退出",
            )
        };
        put(f, inset(footer, 2), 0, &keys, p.muted);
    } else {
        let mut x: u16 = 1;
        for (key, label, tap) in [
            (
                "F1",
                a.label("tui.help.short", "Help", "帮助"),
                Tap::Shortcut(KeyCode::F(1).into()),
            ),
            ("^B", a.label("nav.chats", "Chats", "会话"), ctrl('b')),
            (
                "^S",
                if a.panel.library && !a.panel.favorites {
                    a.label("library.search.submit", "Search", "检索")
                } else {
                    a.label("composer.send", "Send", "发送")
                },
                ctrl('s'),
            ),
            ("^P", a.label("nav.roster", "People", "人物"), ctrl('p')),
            (
                "^F",
                a.label("chatlist.search", "Search", "搜索"),
                ctrl('f'),
            ),
            (
                "^K",
                a.label("tui.actions.short", "Actions", "操作"),
                ctrl('k'),
            ),
            (
                "^R",
                a.label("tui.recent.short", "Recent", "消息"),
                ctrl('r'),
            ),
            ("^D", a.label("tui.exit", "Exit", "退出"), ctrl('d')),
            ("^T", a.label("tui.theme", "Theme", "主题"), ctrl('t')),
        ] {
            if key == "^R" && a.panel.current.is_none() {
                continue;
            }
            let width = u16::try_from(label.width()).unwrap_or(w).saturating_add(3);
            if width > w - x.min(w) || !a.color && key == "^T" {
                break;
            }
            let slot = Rect::new(x, h - 1, width, 1);
            put(f, slot, 0, key, p.accent);
            put(f, Rect::new(x + 3, h - 1, width - 3, 1), 0, &label, p.muted);
            a.targets.push((slot, tap));
            x += width + if w >= 90 { 3 } else { 2 };
        }
    }
    if !a.busy {
        f.set_cursor_position(Position::new(
            edit.x + x as u16,
            edit.y + (y - first) as u16,
        ));
        if let Some(s) = &a.suggestions {
            let count = s.choices.len().min(6).min((field.y - 1) as usize);
            let start = (s.index + 1).saturating_sub(count);
            for (i, c) in s.choices.iter().skip(start).take(count).enumerate() {
                let r = Rect::new(field.x, field.y - count as u16 + i as u16, field.width, 1);
                let bg = if i + start == s.index {
                    p.selected
                } else {
                    p.panel
                };
                fill(f, r, bg);
                put(f, inset(r, 2), 0, &c.display, bg);
            }
        }
        menu(f, a, &p);
    }
}
