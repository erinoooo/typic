//! A small text editor, used for single-line fields and the multi-line chat box.

/// The largest text an input field keeps. The service accepts at most 64 KiB of message text;
/// keeping the same bound here means a huge paste cannot make the interface slow first.
const MAX_BYTES: usize = 64 * 1024;

/// Text with a cursor. The cursor is a character index, so editing never splits a character.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    text: String,
    cursor: usize,
}

impl TextInput {
    pub fn new(text: &str) -> Self {
        Self {
            cursor: text.chars().count(),
            text: text.to_owned(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn len_chars(&self) -> usize {
        self.text.chars().count()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    pub fn set(&mut self, text: &str) {
        *self = Self::new(text);
    }

    /// The cursor as (line, column), both counted in characters.
    pub fn cursor_line_col(&self) -> (usize, usize) {
        let before: String = self.text.chars().take(self.cursor).collect();
        let line = before.matches('\n').count();
        let column = before.rsplit('\n').next().unwrap_or("").chars().count();
        (line, column)
    }

    pub fn insert(&mut self, c: char) {
        if self.text.len() + c.len_utf8() > MAX_BYTES {
            return;
        }
        let at = self.byte_index(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }

    /// Inserts pasted text in one operation. Line endings are normalised and tabs become
    /// spaces. The text is capped to the same size the service accepts.
    pub fn insert_str(&mut self, pasted: &str) {
        let room = MAX_BYTES.saturating_sub(self.text.len());
        let mut cleaned = String::with_capacity(pasted.len().min(room));
        for c in pasted.chars() {
            let addition = if c == '\t' { ' ' } else { c };
            if c == '\r' {
                continue;
            }
            if cleaned.len() + addition.len_utf8() > room {
                break;
            }
            cleaned.push(addition);
        }
        if cleaned.is_empty() {
            return;
        }
        let at = self.byte_index(self.cursor);
        let added = cleaned.chars().count();
        self.text.insert_str(at, &cleaned);
        self.cursor += added;
    }

    pub fn newline(&mut self) {
        self.insert('\n');
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.len_chars() {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        if self.cursor < self.len_chars() {
            self.cursor += 1;
        }
    }

    /// Moves to the start of the current line.
    pub fn home(&mut self) {
        let byte = self.byte_index(self.cursor);
        self.cursor = match self.text[..byte].rfind('\n') {
            Some(newline) => self.text[..newline].chars().count() + 1,
            None => 0,
        };
    }

    /// Moves to the end of the current line.
    pub fn end(&mut self) {
        let byte = self.byte_index(self.cursor);
        self.cursor = match self.text[byte..].find('\n') {
            Some(offset) => self.cursor + self.text[byte..byte + offset].chars().count(),
            None => self.len_chars(),
        };
    }

    /// Deletes the word before the cursor (Ctrl+W).
    pub fn delete_word_back(&mut self) {
        let end = self.byte_index(self.cursor);
        let mut start = end;
        let mut seen_word = false;
        for (index, character) in self.text[..end].char_indices().rev() {
            if character.is_whitespace() {
                if seen_word {
                    break;
                }
                start = index;
            } else {
                seen_word = true;
                start = index;
            }
        }
        if start == end {
            return;
        }
        let removed = self.text[start..end].chars().count();
        self.text.replace_range(start..end, "");
        self.cursor -= removed;
    }

    /// Deletes everything before the cursor on the current line (Ctrl+U).
    pub fn delete_to_line_start(&mut self) {
        let end = self.byte_index(self.cursor);
        let start = self.text[..end]
            .rfind('\n')
            .map_or(0, |newline| newline + 1);
        if start == end {
            return;
        }
        let removed = self.text[start..end].chars().count();
        self.text.replace_range(start..end, "");
        self.cursor -= removed;
    }

    fn byte_index(&self, char_index: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_index)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }
}

/// Applies a key press to a text field. Returns whether the key was used for editing.
pub fn edit(field: &mut TextInput, key: ratatui::crossterm::event::KeyEvent) -> bool {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('u') if control => field.delete_to_line_start(),
        KeyCode::Char('w') if control => field.delete_word_back(),
        KeyCode::Char('a') if control => field.home(),
        KeyCode::Char('e') if control => field.end(),
        KeyCode::Char(c) if !control => field.insert(c),
        KeyCode::Backspace => field.backspace(),
        KeyCode::Delete => field.delete(),
        KeyCode::Left => field.left(),
        KeyCode::Right => field.right(),
        KeyCode::Home => field.home(),
        KeyCode::End => field.end(),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_and_deletes_around_the_cursor() {
        let mut input = TextInput::default();
        for c in "héllo".chars() {
            input.insert(c);
        }
        input.left();
        input.left();
        input.insert('X');
        assert_eq!(input.text(), "hélXlo");
        input.backspace();
        assert_eq!(input.text(), "héllo");
        input.delete();
        assert_eq!(input.text(), "hélo");
        input.home();
        assert_eq!(input.cursor(), 0);
        input.end();
        assert_eq!(input.cursor(), 4);
    }

    #[test]
    fn multi_line_editing_respects_lines() {
        let mut input = TextInput::new("first line");
        input.newline();
        input.insert_str("second\r\nthird");
        assert_eq!(input.text(), "first line\nsecond\nthird");
        let (line, column) = input.cursor_line_col();
        assert_eq!((line, column), (2, 5));
        input.home();
        assert_eq!(input.cursor_line_col(), (2, 0));
    }

    #[test]
    fn a_paste_is_inserted_at_the_cursor_and_capped() {
        let mut input = TextInput::new("ab");
        input.left();
        input.insert_str("X\tY\rZ");
        assert_eq!(input.text(), "aX YZb");
        assert_eq!(input.cursor(), 5);

        let mut long = TextInput::default();
        long.insert_str(&"é".repeat(MAX_BYTES));
        assert!(long.text().len() <= MAX_BYTES);
        assert!(!long.text().is_empty());
    }

    #[test]
    fn word_and_line_deletion() {
        let mut input = TextInput::new("write the report");
        input.delete_word_back();
        assert_eq!(input.text(), "write the ");
        input.delete_to_line_start();
        assert_eq!(input.text(), "");
    }
}
