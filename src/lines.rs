//! A list of lines kept in memory.

use std::cell::RefCell;

#[derive(Default)]
pub struct Lines {
    items: RefCell<Vec<String>>,
}

impl Lines {
    pub fn new(items: Vec<String>) -> Self {
        Self {
            items: RefCell::new(items),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.borrow().is_empty()
    }

    pub fn to_vec(&self) -> Vec<String> {
        self.items.borrow().clone()
    }

    pub fn position(&self, line: &str) -> Option<usize> {
        self.items.borrow().iter().position(|l| l == line)
    }

    pub fn contains(&self, line: &str) -> bool {
        self.position(line).is_some()
    }

    pub fn push(&self, line: String) {
        self.items.borrow_mut().push(line);
    }

    pub fn extend(&self, lines: Vec<String>) {
        if !lines.is_empty() {
            self.items.borrow_mut().extend(lines);
        }
    }

    pub fn remove(&self, position: usize) {
        self.items.borrow_mut().remove(position);
    }

    pub fn replace(&self, lines: Vec<String>) {
        self.items.replace(lines);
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
