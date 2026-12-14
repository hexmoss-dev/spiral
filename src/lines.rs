//! A list of lines kept in memory across UI and folder-loader threads.

use std::sync::{Mutex, MutexGuard};

#[derive(Default)]
pub struct Lines {
    items: Mutex<Vec<String>>,
}

impl Lines {
    pub fn new(items: Vec<String>) -> Self {
        Self {
            items: Mutex::new(items),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<String>> {
        self.items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    pub fn to_vec(&self) -> Vec<String> {
        self.lock().clone()
    }

    pub fn position(&self, line: &str) -> Option<usize> {
        self.lock().iter().position(|l| l == line)
    }

    pub fn contains(&self, line: &str) -> bool {
        self.position(line).is_some()
    }

    pub fn push(&self, line: String) {
        self.lock().push(line);
    }

    pub fn extend(&self, lines: Vec<String>) {
        if !lines.is_empty() {
            self.lock().extend(lines);
        }
    }

    pub fn remove(&self, position: usize) {
        let mut items = self.lock();
        if position < items.len() {
            items.remove(position);
        }
    }

    pub fn replace(&self, lines: Vec<String>) {
        *self.lock() = lines;
    }
}

#[cfg(test)]
mod tests {
    use super::Lines;

    #[test]
    fn pushes_replaces_and_removes_lines() {
        let lines = Lines::new(vec!["a".into()]);
        lines.push("b".into());
        assert_eq!(lines.to_vec(), ["a", "b"]);
        lines.replace(vec!["c".into()]);
        assert_eq!(lines.to_vec(), ["c"]);
        lines.remove(0);
        assert_eq!(lines.to_vec(), Vec::<String>::new());
    }
}
