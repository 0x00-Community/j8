use crate::{Scope, Termination};

#[derive(Clone, Copy)]
pub struct Limits<'x> {
    stop: &'x Termination,
}

impl<'x> Limits<'x> {
    pub fn stop(&self) -> &'x Termination {
        self.stop
    }

    #[must_use]
    pub fn poll(&self) -> bool {
        self.stop.observe()
    }
}

impl<'x> Scope<'_, 'x> {
    pub fn limits(&self) -> Limits<'x> {
        Limits { stop: self.stop }
    }
}
