//! A filterable, scrollable list: the building block for every "choose one" screen.

use super::input::TextInput;

/// A list of labelled items that can be narrowed by typing. Items keep their order.
#[derive(Debug, Clone)]
pub struct Picker<T> {
    items: Vec<(String, T)>,
    query: TextInput,
    /// Indices into `items` that match the query, in display order.
    visible: Vec<usize>,
    /// Position within `visible`.
    cursor: usize,
}

impl<T> Picker<T> {
    pub fn new(items: Vec<(String, T)>) -> Self {
        let mut picker = Self {
            items,
            query: TextInput::default(),
            visible: Vec::new(),
            cursor: 0,
        };
        picker.refilter();
        picker
    }

    /// Replaces the items, keeping the query and the cursor where possible.
    pub fn set_items(&mut self, items: Vec<(String, T)>) {
        self.items = items;
        self.refilter();
    }

    pub fn query(&self) -> &str {
        self.query.text()
    }

    pub fn type_char(&mut self, c: char) {
        self.query.insert(c);
        self.refilter();
        // A new search starts at its best match.
        self.cursor = 0;
    }

    pub fn backspace(&mut self) {
        self.query.backspace();
        self.refilter();
        self.cursor = 0;
    }

    /// Cursor position within the visible items.
    #[cfg(test)]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let last = self.visible.len() as isize - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, last) as usize;
    }

    /// The item under the cursor, with its index into the full item list.
    pub fn selected(&self) -> Option<(usize, &T)> {
        let index = *self.visible.get(self.cursor)?;
        Some((index, &self.items[index].1))
    }

    /// Visible rows as (label, is_selected, item index).
    pub fn rows(&self) -> impl Iterator<Item = (&str, bool, usize)> + '_ {
        self.visible
            .iter()
            .enumerate()
            .map(move |(position, &index)| {
                (self.items[index].0.as_str(), position == self.cursor, index)
            })
    }

    pub fn item(&self, index: usize) -> Option<&T> {
        self.items.get(index).map(|(_, item)| item)
    }

    fn refilter(&mut self) {
        let words: Vec<String> = self
            .query
            .text()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        // Matches are ranked: a name that starts with what was typed comes first, then an exact
        // word, then a word that starts with it, then any other match. Within a rank, the list
        // keeps its own order.
        let mut ranked: Vec<(u8, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, (label, _))| {
                let label = label.to_lowercase();
                if !words.iter().all(|word| label.contains(word.as_str())) {
                    return None;
                }
                let tokens: Vec<&str> = label
                    .split(|c: char| c.is_whitespace() || c == '-' || c == '/' || c == ':')
                    .filter(|t| !t.is_empty())
                    .collect();
                let rank = match words.first() {
                    None => 0,
                    Some(word) if tokens.first().is_some_and(|t| t.starts_with(word.as_str())) => 0,
                    Some(word) if tokens.iter().any(|t| t == word) => 1,
                    Some(word) if tokens.iter().any(|t| t.starts_with(word.as_str())) => 2,
                    Some(_) => 3,
                };
                Some((rank, index))
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        self.visible = ranked.into_iter().map(|(_, index)| index).collect();
        self.cursor = self.cursor.min(self.visible.len().saturating_sub(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker() -> Picker<u32> {
        Picker::new(vec![
            ("OpenAI  gpt models".into(), 1),
            ("Ollama  local models".into(), 2),
            ("Groq  fast open models".into(), 3),
        ])
    }

    #[test]
    fn filters_by_every_word_typed() {
        let mut p = picker();
        assert_eq!(p.len(), 3);
        for c in "open".chars() {
            p.type_char(c);
        }
        assert_eq!(p.len(), 2, "OpenAI and Groq mention 'open'");
        p.type_char(' ');
        p.type_char('m');
        // Both "OpenAI" and "Groq" contain "open" and "m"; the first match is selected.
        assert_eq!(p.selected().map(|(_, v)| *v), Some(1));
    }

    #[test]
    fn cursor_stays_inside_the_visible_rows() {
        let mut p = picker();
        p.move_by(10);
        assert_eq!(p.cursor(), 2);
        p.type_char('o');
        p.type_char('l');
        assert_eq!(p.len(), 1);
        assert_eq!(p.cursor(), 0);
        assert_eq!(p.selected().map(|(_, v)| *v), Some(2));
    }

    #[test]
    fn an_exact_word_beats_a_longer_name_that_contains_it() {
        let mut p = Picker::new(vec![
            ("Ollama Cloud ollama-cloud".to_owned(), 1),
            ("Ollama ollama".to_owned(), 2),
            ("Llamafile llamafile".to_owned(), 3),
        ]);
        p.move_by(2);
        for c in "llama".chars() {
            p.type_char(c);
        }
        assert_eq!(
            p.selected().map(|(_, v)| *v),
            Some(3),
            "a word starting with it ranks above one containing it"
        );
        for _ in 0.."llama".len() {
            p.backspace();
        }
        for c in "ollama".chars() {
            p.type_char(c);
        }
        assert_eq!(p.len(), 2);
        assert_eq!(
            p.selected().map(|(_, v)| *v),
            Some(1),
            "both have the word; list order decides"
        );
    }
}
