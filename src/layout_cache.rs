use std::{cell::RefCell, collections::VecDeque};

// Owned by one overlay so changing the font collection drops all its layouts.
type Style = (f32, f32, f32, i32, bool); // size, width, height, weight, centered
const LIMIT: usize = 48;
pub struct LayoutCache<T>(RefCell<VecDeque<(String, Style, T)>>);

impl<T> Default for LayoutCache<T> {
    fn default() -> Self {
        Self(RefCell::default())
    }
}

impl<T: Clone> LayoutCache<T> {
    pub fn get(&self, text: &str, style: Style) -> Option<T> {
        let mut entries = self.0.borrow_mut();
        let index = entries
            .iter()
            .position(|(s, key, _)| *key == style && s == text)?;
        let entry = entries.remove(index)?;
        let layout = entry.2.clone();
        entries.push_front(entry);
        Some(layout)
    }

    pub fn insert(&self, text: &str, style: Style, layout: T) {
        if text.len() > 2048 {
            return;
        }
        let mut entries = self.0.borrow_mut();
        if entries.len() == LIMIT {
            entries.pop_back();
        }
        entries.push_front((text.to_owned(), style, layout));
    }
}

#[test]
fn layout_cache_tracks_style_and_evicts_least_recent() {
    let cache = LayoutCache::default();
    let style = (12., 90., 40., 400, false);
    for i in 0..LIMIT {
        cache.insert(&i.to_string(), style, i);
    }
    assert_eq!(cache.get("0", (12., 91., 40., 400, false)), None);
    assert_eq!(cache.get("0", style), Some(0));
    cache.insert("new", style, LIMIT);
    assert_eq!(cache.get("1", style), None);
    assert_eq!(cache.get("0", style), Some(0));
}
