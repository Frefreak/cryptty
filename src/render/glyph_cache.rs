use std::collections::HashMap;

use crate::terminal::FontStyle;

type Key = (char, FontStyle);

pub(super) struct GlyphCache<T> {
    ascii: Box<[[Option<T>; 128]; 4]>,
    other: HashMap<Key, T>,
    len: usize,
}

impl<T> Default for GlyphCache<T> {
    fn default() -> Self {
        Self {
            ascii: Box::new([const { [const { None }; 128] }; 4]),
            other: HashMap::new(),
            len: 0,
        }
    }
}

impl<T> GlyphCache<T> {
    pub fn get(&self, &(ch, font): &Key) -> Option<&T> {
        if ch.is_ascii() {
            self.ascii[font.index()][ch as usize].as_ref()
        } else {
            self.other.get(&(ch, font))
        }
    }

    pub fn insert(&mut self, (ch, font): Key, value: T) {
        let previous = if ch.is_ascii() {
            self.ascii[font.index()][ch as usize].replace(value)
        } else {
            self.other.insert((ch, font), value)
        };
        self.len += usize::from(previous.is_none());
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn clear(&mut self) {
        for slot in self.ascii.iter_mut().flatten() {
            *slot = None;
        }
        self.other.clear();
        self.len = 0;
    }
}
