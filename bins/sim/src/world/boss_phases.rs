// SPDX-License-Identifier: AGPL-3.0-or-later
//! The boss phases that the retail server sets from a boss's health
//! (`Javelin::BossPhaseComponentReplicatedState` `m_bossPhase`) for the encounter bosses whose
//! phase no tree of ours sets. The phase goes on the boss's card ([`SimWorld::boss_phases`]) and
//! is what an encounter's `BossPhase` objective waits for
//! ([`super::dungeon_script::ScriptHost::boss_phase`]).
//!
//! - Valoth, Tempest High Priest (`Damned_Cultist_Named_03`, encounter
//!   `WorldEvent_SpawnGroup_Chaplain_Encounter`): phase 1 below 95 % of his health, phase 3 at
//!   his death. His `Sub-Phase_00 - Fight Boss to 50` waits for phase 1, and only then his
//!   `Sub-Phase_01 - Spawn Swarmer Portals` opens the portals of his swarmers. Observed: in the
//!   retail fight of 2026-11-30 (`own/Valoth Retail Fight`) phase 1 came 22 ms after the hit that
//!   took him from 2248.7 to 2191.6 of 2340 (96.1 % to 93.7 %, unix 1796043242.080 s), and his
//!   first portal 72 ms after that hit; in `12-9_demonstorm2` it came with the first hit, 2340 to
//!   2155.4 (92.1 %, 1790516556.715 s); his slice holds 95.0 beside its `Boss_Phase` entries
//!   (Inferred: the threshold, the one round value in the observed range). In both fights he kept
//!   fighting and took every hit in phase 1 (no invulnerability, no vanish: his tree's phase 1
//!   branch reads the tree fact `Boss_Phase`, which this phase does not set), and his card showed
//!   phase 3 at his death (1796043272.301 s, 1790516579.728 s). No phase 2 came.

use nw_formats::objectstream::lowercase_crc32;

use super::SimWorld;

/// The phase rule of one boss.
struct BossPhaseRule {
    /// The boss's vitals id.
    vitals_id: &'static str,
    /// Each phase and the share of the max health below which it starts.
    below_share: &'static [(f64, u32)],
    /// The phase its death sets.
    death_phase: u32,
}

/// Valoth's phase 1 (module text).
const VALOTH_PHASE_1: (f64, u32) = (0.95, 1);
/// Valoth's phase at his death (module text).
const VALOTH_DEATH_PHASE: u32 = 3;

/// The bosses whose phases follow their health.
const RULES: [BossPhaseRule; 1] = [BossPhaseRule {
    vitals_id: "Damned_Cultist_Named_03",
    below_share: &[VALOTH_PHASE_1],
    death_phase: VALOTH_DEATH_PHASE,
}];

/// The phase rule of the boss of vitals id `vitals` (CRC-32 of the lowercase id).
fn rule_of(vitals: u32) -> Option<&'static BossPhaseRule> {
    RULES
        .iter()
        .find(|rule| lowercase_crc32(rule.vitals_id) == vitals)
}

/// The phase a boss of rule `rule` is in at `share` of its max health (0 is its death), when it
/// left phase 0.
fn phase_at(rule: &BossPhaseRule, share: f64) -> Option<u32> {
    if share <= 0.0 {
        return Some(rule.death_phase);
    }
    rule.below_share
        .iter()
        .filter(|(below, _)| share < *below)
        .map(|(_, phase)| *phase)
        .max()
}

impl SimWorld {
    /// The phases of the encounter bosses of this sim's open world and instance that have a phase
    /// rule: each takes the phase of its health now, and never goes back to a lower one.
    pub(super) fn tick_boss_phases(&mut self) {
        let mobs: Vec<u64> = self
            .world_events
            .iter()
            .chain(self.dungeon_run.iter())
            .flat_map(super::dungeon_script::DungeonRun::mobs)
            .collect();
        for mob in mobs {
            let Some(rule) = self.mobs.vitals_of(mob).and_then(rule_of) else {
                continue;
            };
            if self.mobs.health(mob).is_none() {
                continue;
            }
            let Some(phase) = phase_at(rule, self.health_share(mob)) else {
                continue;
            };
            if self
                .boss_phases
                .get(&mob)
                .is_none_or(|known| *known < phase)
            {
                tracing::info!(mob, phase, vitals = rule.vitals_id, "boss phase");
                self.boss_phases.insert(mob, phase);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nw_content::combat::{CombatData, CombatRows, MobType};
    use nw_world::dungeon_scripts::{
        DungeonScripts, Encounter, LevelScript, OPEN_WORLD_LEVEL, ObjectiveSpec, Spawn, Stage,
        StageObjective, Target, TargetMob, TargetSlice,
    };

    use super::*;
    use crate::combat::test_support::{TEST_LEVEL, TEST_MOB, test_source};
    use crate::combat::tests::test_combat;
    use crate::world::tests::{
        MANY, MAX_PLAYERS, NOW, SERVER_TIME, admit_at, settings, table, world_with_combat,
    };

    const VALOTH_ID: &str = "Damned_Cultist_Named_03";

    fn target(vitals_id: &str) -> Target {
        Target {
            name: vitals_id.to_owned(),
            slices: vec![TargetSlice {
                path: format!(
                    "slices/characters/{}.dynamicslice",
                    vitals_id.to_lowercase()
                ),
                percent: 100,
                mob: Some(TargetMob {
                    vitals_id: vitals_id.to_owned(),
                    category_id: String::new(),
                    level: TEST_LEVEL,
                }),
                ..TargetSlice::default()
            }],
        }
    }

    /// A world whose open world encounter spawns Valoth, waits for his boss phase 1 as his
    /// `Sub-Phase_00 - Fight Boss to 50` does, then spawns an add as his portals stage does: the
    /// phase follows his health, the card's phase and the encounter see it.
    #[test]
    fn valoth_s_health_sets_his_phase_and_his_encounter_goes_on_at_phase_one() {
        const PLAYER: u64 = 1;
        const STEP_MS: u64 = 500;
        const VALOTH_TARGET: usize = 0;
        const ADD_TARGET: usize = 1;
        let mut source = test_source();
        source
            .base_types
            .push((VALOTH_ID.to_owned(), MobType::PLAIN));
        let mut combat = test_combat();
        combat.data = Arc::new(CombatData::build(source, &CombatRows::default()).expect("rows"));
        let mut world = world_with_combat(settings(MANY, MAX_PLAYERS), combat);
        world.set_table(&table(&["sim-a"])).expect("table");
        world
            .admit(&admit_at(PLAYER, 100.0, true), NOW, SERVER_TIME)
            .expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        let at = world
            .world
            .get::<crate::world::Body>(entity)
            .expect("body")
            .motion
            .position();
        let stage = |name: &str, target: usize, kind: ObjectiveSpec| Stage {
            name: name.to_owned(),
            spawns: vec![Spawn {
                target,
                count: 1,
                ..Spawn::default()
            }],
            objectives: vec![StageObjective {
                time_limit_s: 0,
                succeed_on_timeout: false,
                failure: false,
                kind,
            }],
            ..Stage::default()
        };
        let encounter = Encounter {
            name: "WorldEvent_SpawnGroup_Chaplain_Encounter".to_owned(),
            position: [at.x, at.y, at.z],
            auto_activate: true,
            top_stages: vec![0, 1],
            stages: vec![
                stage(
                    "Sub-Phase_00 - Fight Boss to 50",
                    VALOTH_TARGET,
                    ObjectiveSpec::BossPhase {
                        target: Some(VALOTH_TARGET),
                        phase: VALOTH_PHASE_1.1,
                    },
                ),
                stage(
                    "Sub-Phase_01 - Spawn Swarmer Portals",
                    ADD_TARGET,
                    ObjectiveSpec::SliceDestroyed {
                        target: Some(VALOTH_TARGET),
                        required: 1,
                    },
                ),
            ],
            targets: vec![target(VALOTH_ID), target(TEST_MOB)],
            ..Encounter::default()
        };
        world.settings.world_events = true;
        world.content = Arc::new(crate::player_content::PlayerContent {
            dungeon_scripts: DungeonScripts {
                game_modes: [(
                    OPEN_WORLD_LEVEL.to_owned(),
                    LevelScript {
                        level: OPEN_WORLD_LEVEL.to_owned(),
                        encounters: vec![encounter],
                        ..LevelScript::default()
                    },
                )]
                .into_iter()
                .collect(),
            },
            ..(*world.content).clone()
        });
        let mut now = NOW;
        let mut run_for = |world: &mut SimWorld, steps: u64| {
            for _ in 0..steps {
                now += STEP_MS;
                world.tick(now, SERVER_TIME + now).expect("tick");
            }
            now
        };
        let of_kind = |world: &SimWorld, vitals_id: &str| -> Vec<u64> {
            world
                .world_events
                .iter()
                .flat_map(super::super::dungeon_script::DungeonRun::mobs)
                .filter(|mob| world.mobs.vitals_of(*mob) == Some(lowercase_crc32(vitals_id)))
                .collect()
        };
        run_for(&mut world, 3);
        let valoth = of_kind(&world, VALOTH_ID);
        assert_eq!(valoth.len(), 1, "Valoth stands");
        let valoth = valoth[0];
        let max = world.mobs.get_mut(valoth).expect("Valoth").health.max();
        let take_to = |world: &mut SimWorld, share: f64| {
            let mob = world.mobs.get_mut(valoth).expect("Valoth");
            // A share of a few hundred points.
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "points"
            )]
            let wanted = (f64::from(max) * share) as u32;
            let current = mob.health.current();
            mob.health.take(current - wanted);
        };
        take_to(&mut world, 0.96);
        run_for(&mut world, 2);
        assert_eq!(world.boss_phases.get(&valoth), None, "96 %: phase 0");
        assert!(of_kind(&world, TEST_MOB).is_empty(), "no add in phase 0");
        take_to(&mut world, 0.94);
        run_for(&mut world, 3);
        assert_eq!(world.boss_phases.get(&valoth), Some(&VALOTH_PHASE_1.1));
        assert_eq!(
            of_kind(&world, TEST_MOB).len(),
            1,
            "the phase 1 stage spawned its add"
        );
        take_to(&mut world, 0.0);
        let killed_at = run_for(&mut world, 0);
        world.mobs.died(valoth, killed_at);
        run_for(&mut world, 1);
        assert_eq!(world.boss_phases.get(&valoth), Some(&VALOTH_DEATH_PHASE));
    }

    #[test]
    fn valoth_enters_phase_one_below_ninety_five_percent_and_three_at_his_death() {
        let valoth = rule_of(lowercase_crc32("damned_cultist_named_03")).expect("Valoth's rule");
        // The retail health of his two fights, of 2340 (module text).
        let share = |health: f64| health / 2340.0;
        assert_eq!(phase_at(valoth, 1.0), None, "a fresh boss");
        assert_eq!(
            phase_at(valoth, share(2248.7)),
            None,
            "the first hit of the own fight"
        );
        assert_eq!(phase_at(valoth, share(2191.6)), Some(1), "its second hit");
        assert_eq!(
            phase_at(valoth, share(2155.4)),
            Some(1),
            "the quest fight's first hit"
        );
        assert_eq!(phase_at(valoth, share(43.7)), Some(1));
        assert_eq!(phase_at(valoth, 0.0), Some(VALOTH_DEATH_PHASE));
        assert!(rule_of(lowercase_crc32("damned_cultist_named_02")).is_none());
    }
}
