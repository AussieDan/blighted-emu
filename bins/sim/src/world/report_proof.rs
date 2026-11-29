// SPDX-License-Identifier: AGPL-3.0-or-later
//! This sim's part of the proof of a player report (anti-cheat notes 2026-11-28, build step 6):
//! the social service asks the sims of the reporter and of the reported player
//! ([`nw_bus::ReportProofQuery`]) for the player's place and its last refused actions.
//!
//! The refused actions are those that the flag score counts ([`super::anti_cheat`]): a move
//! too fast or not finite, a teleport, an attack faster than the weapon, and the other
//! counted refusals. A burst of one kind (a lagged client) keeps one refusal in each
//! [`COUNT_GAP_MS`], as the score counts it. They live on this sim only: a handoff leaves them
//! on the sim before, where they go after [`REFUSAL_KEEP_MS`].

use std::collections::{HashMap, VecDeque};

use bevy_ecs::entity::Entity;
use nw_bus::{ReportPlace, ReportProofAnswer, ReportRefusal};
use uuid::Uuid;

use super::anti_cheat::COUNT_GAP_MS;
use super::{Body, Player, SimWorld};

/// The refused actions of each player that a report keeps, newest last (Inferred: with one of
/// each kind a second, more than a flag needs to show what the player did).
pub(super) const REFUSALS_KEPT: usize = 20;
/// How long a refused action stays for a report (Inferred: a player sees a cheat, opens the
/// report window and sends it in some minutes).
pub(super) const REFUSAL_KEEP_MS: u64 = 900_000;

/// The last refused actions of this sim's players, by character.
#[derive(Debug, Default)]
pub(super) struct RecentRefusals {
    by_character: HashMap<Uuid, VecDeque<ReportRefusal>>,
}

impl RecentRefusals {
    /// Keeps `refusal` of `character`, unless one of its source and reason came less than
    /// [`COUNT_GAP_MS`] before it; the oldest goes when there are [`REFUSALS_KEPT`].
    fn note(&mut self, character: Uuid, refusal: ReportRefusal) {
        let kept = self.by_character.entry(character).or_default();
        let repeat = kept.iter().rev().any(|before| {
            before.source == refusal.source
                && before.reason == refusal.reason
                && refusal.at_unix_ms.saturating_sub(before.at_unix_ms) < COUNT_GAP_MS
        });
        if repeat {
            return;
        }
        if kept.len() >= REFUSALS_KEPT {
            kept.pop_front();
        }
        kept.push_back(refusal);
    }

    /// The refusals of `character` of the last [`REFUSAL_KEEP_MS`] before `now_unix_ms`,
    /// oldest first.
    fn of(&self, character: Uuid, now_unix_ms: u64) -> Vec<ReportRefusal> {
        self.by_character
            .get(&character)
            .into_iter()
            .flatten()
            .filter(|refusal| is_recent(refusal, now_unix_ms))
            .cloned()
            .collect()
    }

    /// Forgets the refusals older than [`REFUSAL_KEEP_MS`] before `now_unix_ms`, and the
    /// players with none left.
    pub(super) fn forget_old(&mut self, now_unix_ms: u64) {
        self.by_character.retain(|_, kept| {
            kept.retain(|refusal| is_recent(refusal, now_unix_ms));
            !kept.is_empty()
        });
    }
}

/// Whether `refusal` is of the last [`REFUSAL_KEEP_MS`] before `now_unix_ms`.
fn is_recent(refusal: &ReportRefusal, now_unix_ms: u64) -> bool {
    now_unix_ms.saturating_sub(refusal.at_unix_ms) < REFUSAL_KEEP_MS
}

impl SimWorld {
    /// Keeps the refused action of `source` and `reason` of player `entity`, now, at its place,
    /// for the proof of a report of it.
    pub(super) fn note_report_refusal(&mut self, entity: Entity, source: &str, reason: &str) {
        let Some((character, at)) = self.world.get::<Player>(entity).and_then(|player| {
            let at = self.world.get::<Body>(entity)?.motion.position();
            Some((player.character, at))
        }) else {
            return;
        };
        let refusal = ReportRefusal {
            at_unix_ms: self.unix_ms(),
            source: source.to_owned(),
            reason: reason.to_owned(),
            position: [at.x, at.y, at.z],
        };
        self.anti_cheat.recent.note(character, refusal);
    }

    /// The answer to the social service's [`nw_bus::ReportProofQuery`] for `character`: its
    /// place when it is on this sim, and its refusals of the last [`REFUSAL_KEEP_MS`].
    pub fn report_proof(&self, character: Uuid) -> ReportProofAnswer {
        let place = self
            .by_connection
            .values()
            .find(|entity| {
                self.world
                    .get::<Player>(**entity)
                    .is_some_and(|player| player.character == character)
            })
            .and_then(|entity| self.world.get::<Body>(*entity))
            .map(|body| {
                let at = body.motion.position();
                ReportPlace {
                    level: self.settings.level.folder.to_owned(),
                    position: [at.x, at.y, at.z],
                }
            });
        ReportProofAnswer {
            place,
            refusals: self.anti_cheat.recent.of(character, self.unix_ms()),
        }
    }
}

#[cfg(test)]
mod tests {
    use nw_sim_core::Position;

    use super::*;
    use crate::world::tests::{NOW, connection, join, world_with_spawns};

    const CHARACTER: Uuid = Uuid::from_u128(5);
    const AT_UNIX_MS: u64 = 1_800_000_000_000;
    const PLAYER: u64 = 7;
    /// The time between two moves of a client (one each tick).
    const MOVE_GAP_MS: u64 = 33;
    /// A jump that the test sim's limits (5 m/s, a 5 m budget) call a teleport.
    const TELEPORT_M: f32 = 600.0;

    fn refusal(reason: &str, at_unix_ms: u64) -> ReportRefusal {
        ReportRefusal {
            at_unix_ms,
            source: "move".to_owned(),
            reason: reason.to_owned(),
            position: [1.0, 2.0, 3.0],
        }
    }

    fn reasons(refusals: &[ReportRefusal]) -> Vec<(&str, u64)> {
        refusals
            .iter()
            .map(|refusal| (refusal.reason.as_str(), refusal.at_unix_ms))
            .collect()
    }

    #[test]
    fn a_teleport_of_a_player_is_in_its_proof_with_its_place() {
        let mut world = world_with_spawns(Vec::new());
        join(&mut world, PLAYER, 0.0);
        let entity = world.player_by_number(PLAYER).expect("player");
        let character = world.world.get::<Player>(entity).expect("player").character;
        let at = world
            .world
            .get::<Body>(entity)
            .expect("body")
            .motion
            .position();
        let east = |metres: f32| Position {
            x: at.x + metres,
            ..at
        };
        assert!(
            world
                .move_to(&connection(PLAYER), east(1.0), NOW + MOVE_GAP_MS)
                .is_ok()
        );
        assert!(
            world
                .move_to(&connection(PLAYER), east(TELEPORT_M), NOW + 2 * MOVE_GAP_MS)
                .is_err()
        );
        let proof = world.report_proof(character);
        let here = world
            .world
            .get::<Body>(entity)
            .expect("body")
            .motion
            .position();
        assert_eq!(
            proof.place,
            Some(ReportPlace {
                level: world.settings.level.folder.to_owned(),
                position: [here.x, here.y, here.z],
            })
        );
        let [refusal]: [ReportRefusal; 1] = proof.refusals.try_into().expect("one refusal");
        assert_eq!(
            (refusal.source.as_str(), refusal.reason.as_str()),
            ("move", "teleport")
        );
        assert_eq!(
            refusal.position,
            [here.x, here.y, here.z],
            "the place it was kept at"
        );
        let stranger = world.report_proof(Uuid::from_u128(999));
        assert_eq!(stranger, ReportProofAnswer::default(), "not on this sim");
    }

    #[test]
    fn a_burst_of_one_kind_keeps_one_refusal_a_gap() {
        let mut recent = RecentRefusals::default();
        recent.note(CHARACTER, refusal("too_fast", AT_UNIX_MS));
        recent.note(
            CHARACTER,
            refusal("too_fast", AT_UNIX_MS + COUNT_GAP_MS - 1),
        );
        recent.note(CHARACTER, refusal("teleport", AT_UNIX_MS + 1));
        recent.note(CHARACTER, refusal("too_fast", AT_UNIX_MS + COUNT_GAP_MS));
        assert_eq!(
            reasons(&recent.of(CHARACTER, AT_UNIX_MS + COUNT_GAP_MS)),
            [
                ("too_fast", AT_UNIX_MS),
                ("teleport", AT_UNIX_MS + 1),
                ("too_fast", AT_UNIX_MS + COUNT_GAP_MS),
            ]
        );
        assert!(recent.of(Uuid::from_u128(6), AT_UNIX_MS).is_empty());
    }

    #[test]
    fn only_the_last_refusals_are_kept() {
        let mut recent = RecentRefusals::default();
        for count in 0..=REFUSALS_KEPT as u64 {
            recent.note(
                CHARACTER,
                refusal("too_fast", AT_UNIX_MS + count * COUNT_GAP_MS),
            );
        }
        let kept = recent.of(CHARACTER, AT_UNIX_MS + REFUSALS_KEPT as u64 * COUNT_GAP_MS);
        assert_eq!(kept.len(), REFUSALS_KEPT);
        assert_eq!(
            kept[0].at_unix_ms,
            AT_UNIX_MS + COUNT_GAP_MS,
            "the oldest went"
        );
    }

    #[test]
    fn old_refusals_leave_the_proof_and_then_the_memory() {
        let mut recent = RecentRefusals::default();
        recent.note(CHARACTER, refusal("too_fast", AT_UNIX_MS));
        recent.note(CHARACTER, refusal("teleport", AT_UNIX_MS + COUNT_GAP_MS));
        let later = AT_UNIX_MS + REFUSAL_KEEP_MS;
        assert_eq!(
            reasons(&recent.of(CHARACTER, later)),
            [("teleport", AT_UNIX_MS + COUNT_GAP_MS)]
        );
        recent.forget_old(later);
        assert_eq!(recent.by_character[&CHARACTER].len(), 1);
        recent.forget_old(later + COUNT_GAP_MS);
        assert!(
            recent.by_character.is_empty(),
            "a player with none left goes"
        );
    }
}
