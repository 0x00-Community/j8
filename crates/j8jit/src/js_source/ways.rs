//! Loads of a property that met objects of several shapes.

use alloc::vec::Vec;

use j8executor::PropertyWay;
use j8framework::{Layout, Lazy, ShapeKey};

use super::JsSource;
use crate::js_nodes::{Spot, Way, Ways};

impl JsSource<'_, '_> {
    /// The ways by which the load at `pc` found the property, and whether that is all it met; `None` when machine code knows none.
    pub(super) fn ways(&self, pc: u32, name: &str) -> Option<(Ways, bool)> {
        let seen = self.f.ways(pc as usize)?;
        let most = seen.ways.len();
        let shapes: Vec<_> = seen.ways.into_iter().filter_map(|w| self.way(w)).collect();
        let all = seen.all && shapes.len() == most;
        if shapes.is_empty() && !seen.arrays && !seen.strings {
            return None;
        }
        for way in &shapes {
            self.u.keep(way.shape);
            way.chain.iter().for_each(|&s| self.u.keep(Some(s)));
        }
        Some((Ways { shapes, arrays: seen.arrays, strings: seen.strings, lazy: Lazy::possible(name) }, all))
    }

    /// Whether the load at `pc` found the property in objects of several shapes, and in nothing else.
    pub(super) fn has_ways(&self, pc: u32) -> bool {
        self.f.ways(pc as usize).is_some_and(|seen| seen.all && seen.ways.len() > 1 && seen.ways.into_iter().all(|w| self.way(w).is_some()))
    }

    fn way(&self, w: PropertyWay) -> Option<Way> {
        let spot = match w.slot {
            // Without a shape an object has no property of its own, or a dictionary
            Some(_) if w.shape.is_none() && w.chain.is_empty() => return None,
            Some(slot) => Some(self.spot(w.chain.last().copied().or(w.shape), slot)?),
            None => None,
        };
        Some(Way { shape: w.shape, typed: w.typed, chain: w.chain, spot })
    }

    fn spot(&self, shape: Option<ShapeKey>, slot: usize) -> Option<Spot> {
        Some(match slot.checked_sub(Layout::INLINE_PROPS) {
            None => Spot::Inline(Layout::OBJECT_INLINE + slot * Layout::CELL),
            Some(i) if Self::is_flat(shape, slot) => Spot::Leaf(Layout::STORE_CELLS + i * Layout::CELL),
            Some(_) => Spot::Stored(self.path(shape, slot)?),
        })
    }
}
