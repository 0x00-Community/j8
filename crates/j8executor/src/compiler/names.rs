use core::ops::Deref;

use rustc_hash::FxHashMap;

pub(crate) trait Named<'a> {
    fn name(&self) -> &'a str;
}

impl<'a, T> Named<'a> for (&'a str, T) {
    fn name(&self) -> &'a str {
        self.0
    }
}

const MANY: usize = 16;

/// Entries looked up by name; the first of a name wins. Most scopes have a few, and reading along them is quickest.
/// The top level of a bundle has thousands, so past [`MANY`] they are indexed too.
pub(crate) struct Names<'a, T> {
    entries: Vec<T>,
    index: FxHashMap<&'a str, usize>,
}

impl<T> Default for Names<'_, T> {
    fn default() -> Self {
        Self { entries: Vec::new(), index: FxHashMap::default() }
    }
}

impl<'a, T: Named<'a>> Names<'a, T> {
    pub fn push(&mut self, entry: T) {
        let at = self.entries.len();
        self.entries.push(entry);
        if at >= MANY {
            let new = if at == MANY { 0 } else { at };
            for (at, entry) in self.entries.iter().enumerate().skip(new) {
                self.index.entry(entry.name()).or_insert(at);
            }
        }
    }

    fn position(&self, name: &str) -> Option<usize> {
        if self.entries.len() > MANY { self.index.get(name).copied() } else { self.entries.iter().position(|e| e.name() == name) }
    }

    pub fn get(&self, name: &str) -> Option<&T> {
        self.position(name).map(|at| &self.entries[at])
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut T> {
        self.position(name).map(|at| &mut self.entries[at])
    }
}

impl<T> Deref for Names<'_, T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.entries
    }
}

impl<'a, T: Named<'a>> FromIterator<T> for Names<'a, T> {
    fn from_iter<I: IntoIterator<Item = T>>(entries: I) -> Self {
        let mut names = Self::default();
        entries.into_iter().for_each(|entry| names.push(entry));
        names
    }
}

impl<'a, T: Named<'a>, const N: usize> From<[T; N]> for Names<'a, T> {
    fn from(entries: [T; N]) -> Self {
        entries.into_iter().collect()
    }
}

impl<'n, T> IntoIterator for &'n Names<'_, T> {
    type Item = &'n T;
    type IntoIter = core::slice::Iter<'n, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_of_a_name_is_found_below_and_above_the_index() {
        let text: Vec<String> = (0..MANY * 3).map(|n| format!("n{}", n % (MANY + 5))).collect();
        let mut names = Names::default();
        for (at, name) in text.iter().enumerate() {
            names.push((name.as_str(), at));
            for name in &text {
                let first = text[..=at].iter().position(|t| t == name);
                assert_eq!(names.get(name).map(|n| n.1), first, "{name} among {} names", at + 1);
            }
            assert!(names.get("absent").is_none());
        }
        names.get_mut("n3").expect("a name to change").1 = 99;
        assert_eq!(names.get("n3").map(|n| n.1), Some(99));
        assert_eq!(names.len(), text.len());
    }
}
