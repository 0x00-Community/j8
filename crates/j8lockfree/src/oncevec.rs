use crate::OnceBox;
use crate::segments::Segments;

/// Places by number, each written once, in any order and from any thread.
pub struct OnceVec<T>(Segments<OnceBox<T>>);

impl<T> Default for OnceVec<T> {
    fn default() -> Self {
        Self(Segments::default())
    }
}

impl<T> OnceVec<T> {
    pub fn get(&self, i: usize) -> Option<&T> {
        self.0.slot(i).get()
    }

    /// What is at `i`: `f`'s value, unless something was there already.
    pub fn get_or_init(&self, i: usize, f: impl FnOnce() -> T) -> &T {
        self.0.slot(i).get_or_init(f)
    }
}
