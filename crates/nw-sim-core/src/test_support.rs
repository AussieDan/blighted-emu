// SPDX-License-Identifier: AGPL-3.0-or-later
//! Grounds for tests (feature `test-util`).

use crate::movement::Ground;
pub use crate::movement::NoGround;

/// A level with flat ground at one height everywhere.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlatGround(pub f32);

impl Ground for FlatGround {
    fn height_at(&self, _: f32, _: f32) -> Option<f32> {
        Some(self.0)
    }
}
