// SPDX-License-Identifier: AGPL-3.0-or-later
//! An open world encounter's boss as a game master or a test bot fights it:
//! `!queststate boss:<encounter>` and `!questplan boss:<encounter>` (the objective id
//! [`BOSS_OBJECTIVE_PREFIX`] and the encounter's name, `boss:WorldBoss_SpawnGroup_BRIGHTWOOD_Admiral2`)
//! answer in the words of a quest's lines ([`super::gm_chat`], [`super::quest_walk`]), so a bot
//! fights a world boss as it plays a quest. The plan is the kill of the strongest living mob of
//! the encounter (its setup adds, then its boss; before they spawn, its boss's place,
//! [`SimWorld::boss_now_in`]) in the encounter's volume; the objective is done for a player who
//! was in that volume at an end of the encounter ([`super::dungeon_script::DungeonRun::note_win`]).
//! A world boss runs only in its schedule ([`super::schedule_gate`]): a bot opens it first with
//! a game master line (`!schedule Admiral2 2`).

use nw_world::records::VitalsSpawn;

use super::SimWorld;
use super::gm_chat::{QUEST_DONE, QUEST_RUNNING};
use super::quest_walk::{Outcome, StepPlan};

/// The start of the objective id of an open world encounter's boss: `boss:<encounter name>`.
pub(super) const BOSS_OBJECTIVE_PREFIX: &str = "boss:";
/// The task word of a boss objective's plan lines.
const BOSS_TASK: &str = "boss";
/// One kill: the boss.
const ONE: u32 = 1;

/// The encounter name of boss objective `objective` (`boss:<name>`); `None` for another id.
pub(super) fn boss_encounter(objective: &str) -> Option<&str> {
    objective
        .get(..BOSS_OBJECTIVE_PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(BOSS_OBJECTIVE_PREFIX))
        .and_then(|_| objective.get(BOSS_OBJECTIVE_PREFIX.len()..))
        .filter(|name| !name.is_empty())
}

impl SimWorld {
    /// The index of the open world encounter named `name` (any case) on this sim.
    fn open_world_encounter_index(&self, name: &str) -> Option<usize> {
        self.world_events
            .as_ref()?
            .script()
            .encounters
            .iter()
            .position(|encounter| encounter.name.eq_ignore_ascii_case(name))
    }

    /// The `!queststate` lines of boss objective `objective` (encounter `name`) for player
    /// `number`: done once the player was at an end of the encounter.
    pub(super) fn boss_state_lines(&self, number: u64, objective: &str, name: &str) -> Vec<String> {
        let won = self
            .open_world_encounter_index(name)
            .zip(self.world_events.as_ref())
            .is_some_and(|(index, run)| run.won(index, number));
        let word = if won { QUEST_DONE } else { QUEST_RUNNING };
        vec![format!("{word} {objective}")]
    }

    /// The `!questplan` lines of boss objective `boss:<name>` for player `number` at `now_ms`
    /// (Unix ms):
    /// the kill of the encounter's boss, or why it cannot be fought.
    pub(crate) fn boss_plan_lines(&self, number: u64, name: &str, now_ms: u64) -> Vec<String> {
        let plan = match (
            self.world_events.as_ref(),
            self.open_world_encounter_index(name),
        ) {
            (Some(run), Some(index)) => {
                let encounter = &run.script().encounters[index];
                if run.won(index, number) {
                    StepPlan::Wait
                } else if !run.chosen(index) {
                    StepPlan::Stop(
                        Outcome::Broken,
                        format!("{name} is not its spawn group's choice now"),
                    )
                } else if run.running_top(index).is_none()
                    && !self.schedule_allows(encounter.schedule.as_ref(), now_ms)
                {
                    StepPlan::Stop(
                        Outcome::Broken,
                        format!(
                            "the schedule {} of {name} is closed",
                            encounter
                                .schedule
                                .as_ref()
                                .map_or("", |constraint| constraint.schedule.as_str())
                        ),
                    )
                } else {
                    // The fight takes the strongest living mob of the encounter: a world boss
                    // spawns through its point spawner, not through the target its stage tracks
                    // (live 2026-11-29 11:00Z, VM: `WorldBoss_SpawnGroup_BRIGHTWOOD_Admiral2`
                    // tracks the alias `alias_worldboss_admiralbrute`, its boss comes from
                    // `pointspawner_1wp_worldboss_admiralbrute`), and the setup wave's adds die
                    // first.
                    let living = self.encounter_mob_now(index);
                    let fight = self.boss_now_in(Some(run), index, encounter).map(|spawn| {
                        living.map_or(spawn.clone(), |(vitals_id, position)| VitalsSpawn {
                            vitals_id,
                            position,
                            ..spawn
                        })
                    });
                    match fight {
                        Some(spawn) => StepPlan::Kill {
                            spawn,
                            count: ONE,
                            territory: None,
                            spawned: false,
                            encounter: Some(encounter.slice.clone()),
                        },
                        None => StepPlan::Stop(
                            Outcome::Broken,
                            format!("the encounter {name} tracks no boss mob"),
                        ),
                    }
                }
            }
            _ => StepPlan::Stop(
                Outcome::Broken,
                format!("this sim runs no open world encounter {name}"),
            ),
        };
        vec![self.plan_line(BOSS_TASK, &plan)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boss_objective_names_its_encounter() {
        assert_eq!(
            boss_encounter("boss:WorldBoss_SpawnGroup_BRIGHTWOOD_Admiral2"),
            Some("WorldBoss_SpawnGroup_BRIGHTWOOD_Admiral2")
        );
        assert_eq!(boss_encounter("BOSS:Enc_Test"), Some("Enc_Test"));
        assert_eq!(boss_encounter("boss:"), None);
        assert_eq!(boss_encounter("run:DungeonAmrine"), None);
    }

    /// A world boss whose schedule is closed cannot be fought; once a game master opened the
    /// schedule the plan is the kill of its boss, and a player at its end has it done.
    #[test]
    fn a_world_boss_plan_waits_for_its_schedule_then_kills_its_boss() {
        const NOW_MS: u64 = 1_800_000_000_000;
        const PLAYER: u64 = 7;
        const ONE_HOUR: u64 = 1;
        const NAME: &str = "WorldBoss_SpawnGroup_TEST_Admiral2";
        let encounter = nw_world::dungeon_scripts::Encounter {
            name: NAME.to_owned(),
            schedule: Some(nw_world::level_script::ScheduleConstraint {
                schedule: "Admiral2".to_owned(),
                invert: false,
            }),
            ..super::super::run_plan::tests::boss_encounter()
        };
        let mut world = crate::world::tests::world_with_spawns(Vec::new());
        world.world_events = Some(super::super::dungeon_script::DungeonRun::of_open_world(
            nw_world::dungeon_scripts::LevelScript {
                encounters: vec![encounter],
                ..nw_world::dungeon_scripts::LevelScript::default()
            },
            super::super::dungeon_script::OpenWorldRules {
                near_m: 100.0,
                respawn_ms: 60_000,
            },
            &|_| false,
        ));
        let plan = world.boss_plan_lines(PLAYER, NAME, NOW_MS);
        assert!(
            plan[0].contains("the schedule Admiral2 of"),
            "closed: {plan:?}"
        );
        world.open_schedule("Admiral2", ONE_HOUR, NOW_MS);
        let plan = world.boss_plan_lines(PLAYER, NAME, NOW_MS);
        assert!(
            plan[0].starts_with("plan boss kill ") && plan[0].contains(" 1 at "),
            "{plan:?}"
        );
        let objective = format!("{BOSS_OBJECTIVE_PREFIX}{NAME}");
        assert_eq!(
            world.boss_state_lines(PLAYER, &objective, NAME),
            [format!("{QUEST_RUNNING} {objective}")]
        );
        world
            .world_events
            .as_mut()
            .expect("run")
            .note_win(0, [PLAYER]);
        assert_eq!(
            world.boss_state_lines(PLAYER, &objective, NAME),
            [format!("{QUEST_DONE} {objective}")]
        );
    }

    /// Two copies of one world boss slice at two places: the plan of each names the fight area
    /// of its own copy (live 2026-11-29: the Brightwood copy named the Ebonscale one).
    #[test]
    fn a_world_boss_plan_names_the_fight_area_of_its_own_copy() {
        const NOW_MS: u64 = 1_800_000_000_000;
        const PLAYER: u64 = 7;
        const ONE_HOUR: u64 = 1;
        const NEAR: &str = "WorldBoss_SpawnGroup_NEAR_Admiral2";
        const FAR: &str = "WorldBoss_SpawnGroup_FAR_Admiral2";
        const FAR_AT: [f32; 3] = [5_000.0, 5_000.0, 141.0];
        let schedule = Some(nw_world::level_script::ScheduleConstraint {
            schedule: "Admiral2".to_owned(),
            invert: false,
        });
        let near = nw_world::dungeon_scripts::Encounter {
            name: NEAR.to_owned(),
            schedule: schedule.clone(),
            ..super::super::run_plan::tests::boss_encounter()
        };
        let mut far = nw_world::dungeon_scripts::Encounter {
            name: FAR.to_owned(),
            position: FAR_AT,
            detector: None,
            schedule,
            ..near.clone()
        };
        for spawn in far.stages.iter_mut().flat_map(|stage| &mut stage.spawns) {
            for location in &mut spawn.locations {
                *location = FAR_AT;
            }
        }
        let script = nw_world::dungeon_scripts::LevelScript {
            encounters: vec![near, far],
            ..nw_world::dungeon_scripts::LevelScript::default()
        };
        let mut world = crate::world::tests::world_with_spawns(Vec::new());
        world.settings.world_events = true;
        world.content = std::sync::Arc::new(crate::player_content::PlayerContent {
            dungeon_scripts: nw_world::dungeon_scripts::DungeonScripts {
                game_modes: [(
                    nw_world::dungeon_scripts::OPEN_WORLD_LEVEL.to_owned(),
                    script.clone(),
                )]
                .into(),
            },
            ..(*world.content).clone()
        });
        world.world_events = Some(super::super::dungeon_script::DungeonRun::of_open_world(
            script,
            super::super::dungeon_script::OpenWorldRules {
                near_m: 100.0,
                respawn_ms: 60_000,
            },
            &|_| false,
        ));
        world.open_schedule("Admiral2", ONE_HOUR, NOW_MS);
        let plan = world.boss_plan_lines(PLAYER, FAR, NOW_MS);
        assert!(
            plan[0].contains(" around 5000.0 5000.0 141.0"),
            "the far copy's area: {plan:?}"
        );
    }
}
