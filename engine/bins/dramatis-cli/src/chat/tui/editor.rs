//! Cursor offsets are UTF-8 bytes. Motion, deletion and wrapping operate on
//! grapheme clusters, with the same terminal-cell widths as the renderer.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default, Clone)]
pub struct Editor {
    pub text: String,
    pub pos: usize,
}

pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' => c,
            '\t' => ' ',
            c if c.is_control() => '�',
            _ => c,
        })
        .collect()
}

impl Editor {
    pub fn set(&mut self, text: String) {
        self.pos = text.len();
        self.text = text;
    }

    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.pos, text);
        self.pos += text.len();
        // Insertion can join the following grapheme to the inserted one.
        if self.pos < self.text.len() {
            self.pos = self
                .text
                .grapheme_indices(true)
                .map(|(i, _)| i)
                .find(|&i| i >= self.pos)
                .unwrap_or(self.text.len());
        }
    }

    fn prev(&self) -> usize {
        self.text[..self.pos]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.pos
            + self.text[self.pos..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    pub fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('a') if ctrl => self.pos = 0,
            KeyCode::Char('e') if ctrl => self.pos = self.text.len(),
            KeyCode::Char('u') if ctrl => {
                self.text.drain(..self.pos);
                self.pos = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let end = self.pos;
                let head = self.text[..end].trim_end();
                self.pos = head.len() - head.split_whitespace().next_back().unwrap_or("").len();
                self.text.drain(self.pos..end);
            }
            KeyCode::Char(c) if !ctrl && !c.is_control() => self.insert(&c.to_string()),
            KeyCode::Left => self.pos = self.prev(),
            KeyCode::Right => self.pos = self.next(),
            KeyCode::Home => self.pos = self.text[..self.pos].rfind('\n').map_or(0, |i| i + 1),
            KeyCode::End => {
                self.pos = self.text[self.pos..]
                    .find('\n')
                    .map_or(self.text.len(), |i| self.pos + i)
            }
            KeyCode::Backspace => {
                let end = self.pos;
                self.pos = self.prev();
                self.text.drain(self.pos..end);
            }
            KeyCode::Delete => {
                self.text.drain(self.pos..self.next());
            }
            _ => {}
        }
    }

    /// A cursor exactly at the right margin belongs on the next line.
    pub fn layout(&self, width: usize) -> (Vec<&str>, usize, usize) {
        let width = width.max(2);
        let (mut start, mut col) = (0, 0);
        let (mut x, mut y) = (0, 0);
        let mut rows = Vec::new();
        for (i, g) in self.text.grapheme_indices(true) {
            if g != "\n" && col + g.width() > width {
                rows.push(&self.text[start..i]);
                start = i;
                col = 0;
            }
            if i == self.pos {
                (x, y) = (col, rows.len());
            }
            if g == "\n" {
                rows.push(&self.text[start..i]);
                start = i + 1;
                col = 0;
            } else {
                col += g.width();
            }
        }
        rows.push(&self.text[start..]);
        if self.pos == self.text.len() {
            (x, y) = (col, rows.len() - 1);
        }
        if x >= width {
            x = 0;
            y += 1;
            if y >= rows.len() {
                rows.push("");
            }
        }
        (rows, x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_and_joined_graphemes_have_one_edit_step() {
        let mut e = Editor::default();
        e.insert("a你👩‍💻e\u{301}");
        assert_eq!(e.layout(4), (vec!["a你", "👩‍💻e\u{301}"], 3, 1));
        for expected in ["a你👩‍💻", "a你", "a", ""] {
            e.key(KeyCode::Backspace.into());
            assert_eq!(e.text, expected);
        }
        e.insert("你好");
        assert_eq!(e.layout(4), (vec!["你好", ""], 0, 1));
        e.insert("\nnext");
        assert_eq!(e.layout(4), (vec!["你好", "next", ""], 0, 2));
    }
}
