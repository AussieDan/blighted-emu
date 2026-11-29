// SPDX-License-Identifier: AGPL-3.0-or-later
//! Player reports (anti-cheat notes 2026-11-28, build step 6).
//!
//! The retail report window sends a block (2799) and the report (1600) of the same player in
//! one packet, then the client goes back to the HUD (2617 `hud`). Retail answered the block
//! (1866) and nothing for the report (captures `Hive Social` at 133.51 s and `MSQ20-lv65` at
//! 922.04 s: no other message of the service in the seconds after them). So the service sends
//! no answer for a report, and none for a refused one (Inferred: retail has no answer to
//! refuse with).
//!
//! A report keeps its proof (`player_report.proof`, world migration 0051): the time, the
//! client's reason and category, the target's last chat lines ([`CHAT_LINES_KEPT`]) and
//! whether it was online. The sims of the reporter and of the target add each player's place
//! and its last refused actions ([`PendingReport::finish`]), and the insert adds the target's
//! last world audit rows. A reporter sends at most [`crate::throttle::REPORT_LIMIT`]; a report
//! over it is not stored.

use std::collections::VecDeque;

use nw_bus::{BusId, ReportProofAnswer};
use nw_db::PlayerReport;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::effects::Effect;
use crate::throttle::REPORT_LIMIT;
use crate::world::{METRIC_CALLS, REFUSED, RESULT_LABEL, SocialWorld};

/// The chat lines of each player that a report of it keeps, newest last (Inferred: more lines
/// than a chat window shows at once, so a reported line is still there some minutes later).
pub const CHAT_LINES_KEPT: usize = 20;
/// The proof key of the reporter's part.
const REPORTER: &str = "reporter";
/// The proof key of the reported player's part.
const TARGET: &str = "target";
/// The proof key of a player's place.
const PLACE: &str = "place";
/// The proof key of a player's last refused actions.
const REFUSALS: &str = "refusals";

/// One chat line a player said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatLine {
    /// When the service took it, Unix milliseconds.
    pub(crate) at_ms: u64,
    /// The channel's wire value.
    pub(crate) channel: u32,
    /// The text as the player sent it (not filtered).
    pub(crate) body: String,
    /// The player a whisper went to; empty on other channels.
    pub(crate) recipient: String,
}

/// The last [`CHAT_LINES_KEPT`] chat lines of one player.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RecentChat {
    lines: VecDeque<ChatLine>,
}

impl RecentChat {
    /// Keeps `line`; the oldest line goes when there are [`CHAT_LINES_KEPT`].
    pub(crate) fn note(&mut self, line: ChatLine) {
        if self.lines.len() >= CHAT_LINES_KEPT {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }

    /// The lines as proof, oldest first.
    fn to_proof(&self) -> Value {
        self.lines
            .iter()
            .map(|line| {
                json!({
                    "at_ms": line.at_ms,
                    "channel": line.channel,
                    "body": line.body,
                    "recipient": line.recipient,
                })
            })
            .collect()
    }
}

/// A report that waits for the proof of the sims ([`Effect::Report`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingReport {
    /// The report with the service's part of its proof.
    pub report: PlayerReport,
    /// The sim of the reporter; `None` when it is offline.
    pub reporter_sim: Option<BusId>,
    /// The sim of the reported player; `None` when it is offline.
    pub target_sim: Option<BusId>,
}

impl PendingReport {
    /// The report to store, with the answers of the reporter's sim (`reporter`) and of the
    /// target's sim (`target`) in its proof. A sim that did not answer, or a player that is not
    /// online, has a `null` place and no refusals.
    pub fn finish(
        self,
        reporter: Option<ReportProofAnswer>,
        target: Option<ReportProofAnswer>,
    ) -> PlayerReport {
        let mut report = self.report;
        for (party, answer) in [(REPORTER, reporter), (TARGET, target)] {
            let answer = answer.unwrap_or_default();
            if let Some(part) = report.proof.get_mut(party) {
                part[PLACE] = serde_json::to_value(answer.place).unwrap_or(Value::Null);
                part[REFUSALS] = serde_json::to_value(answer.refusals).unwrap_or(Value::Null);
            }
        }
        report
    }
}

impl SocialWorld {
    /// Whether `reporter` may send a report at Unix milliseconds `now_ms` under its
    /// [`REPORT_LIMIT`]; when it may, the report counts. A refused report is logged.
    pub(crate) fn report_allowed(&mut self, reporter: Uuid, now_ms: u64) -> bool {
        let allowed = self
            .people
            .get_mut(&reporter)
            .is_some_and(|person| person.reports.allow(now_ms, REPORT_LIMIT));
        if !allowed {
            metrics::counter!(METRIC_CALLS, RESULT_LABEL => REFUSED).increment(1);
            tracing::info!(%reporter, "report refused: over the report limit");
        }
        allowed
    }

    /// The service's part of the proof of a report of `reported` by `reporter` with the
    /// client's `reason` and `category`, at Unix milliseconds `now_ms`: the sims, the target's
    /// last chat lines and whether it is online. The places and the refusals are `null` and
    /// empty until the sims answer ([`PendingReport::finish`]).
    pub(crate) fn report_proof(
        &self,
        reporter: Uuid,
        reported: Uuid,
        reason: u32,
        category: u32,
        now_ms: u64,
    ) -> Value {
        let target_sim = self.sim_of(reported);
        let chat = self
            .people
            .get(&reported)
            .map_or_else(|| Value::Array(Vec::new()), |target| target.chat.to_proof());
        json!({
            "at_ms": now_ms,
            "reason": reason,
            "category": category,
            REPORTER: { "sim": self.sim_of(reporter), PLACE: null, REFUSALS: [] },
            TARGET: {
                "sim": target_sim,
                "online": target_sim.is_some(),
                "chat": chat,
                PLACE: null,
                REFUSALS: [],
            },
        })
    }

    /// Sends `report` to wait for the proof of its players' sims ([`Effect::Report`]).
    pub(crate) fn queue_report(&mut self, report: PlayerReport) {
        let reporter_sim = self.sim_of(report.reporter);
        let target_sim = self.sim_of(report.reported);
        self.out.push(Effect::Report(PendingReport {
            report,
            reporter_sim,
            target_sim,
        }));
    }
}

#[cfg(test)]
mod tests {
    use nw_bus::{ReportPlace, ReportRefusal};
    use nw_messages::social::ChatChannel;
    use nw_messages::social::chat::SEND_CHAT_MESSAGE_TYPE_INDEX;
    use nw_messages::social::players::REPORT_PLAYER_TYPE_INDEX;

    use super::*;
    use crate::throttle::{REPORT_MIN_GAP_MS, REPORT_WINDOW_MS, REPORTS_PER_WINDOW};
    use crate::world::tests::{NOW_MS, call, character, join, sim, text, world};

    /// The 1600 arguments of a report of `reported` (the retail values of Hive Social).
    fn report_args(reported: u128) -> Vec<u8> {
        let mut args = 4_u32.to_be_bytes().to_vec();
        args.extend(text(&character(reported).hyphenated().to_string()));
        args.extend(text(""));
        args.extend(text("Bob"));
        args.extend(2_u32.to_be_bytes());
        args.extend(text(""));
        args.extend(text("en-US"));
        args
    }

    /// The reports that `effects` hold.
    fn reports(effects: &[Effect]) -> Vec<PendingReport> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Report(pending) => Some(pending.clone()),
                _ => None,
            })
            .collect()
    }

    /// A chat line of character `number` on sim `on` at `now_ms`.
    fn say(world: &mut SocialWorld, number: u128, on: &str, body: &str, now_ms: u64) {
        let mut args = ChatChannel::Global.wire().to_be_bytes().to_vec();
        args.extend(text(body));
        args.extend(text(""));
        args.push(0);
        call(
            world,
            number,
            on,
            SEND_CHAT_MESSAGE_TYPE_INDEX,
            &args,
            now_ms,
        );
    }

    #[test]
    fn a_report_carries_the_time_the_reason_the_sims_and_the_last_chat_lines_of_the_target() {
        let mut world = world();
        join(&mut world, 1, "Ann", "sim-a");
        join(&mut world, 2, "Bob", "sim-b");
        say(&mut world, 1, "sim-a", "a line of the reporter", NOW_MS);
        say(&mut world, 2, "sim-b", "a first line", NOW_MS);
        say(&mut world, 2, "sim-b", "a second line", NOW_MS + 1_000);
        let effects = call(
            &mut world,
            1,
            "sim-a",
            REPORT_PLAYER_TYPE_INDEX,
            &report_args(2),
            NOW_MS + 2_000,
        );
        let [pending]: [PendingReport; 1] = reports(&effects).try_into().expect("one report");
        assert_eq!(pending.reporter_sim, Some(sim("sim-a")));
        assert_eq!(pending.target_sim, Some(sim("sim-b")));
        let report = &pending.report;
        assert_eq!(
            (report.reporter, report.reported),
            (character(1), character(2))
        );
        assert_eq!(
            report.proof,
            json!({
                "at_ms": NOW_MS + 2_000,
                "reason": 4,
                "category": 2,
                "reporter": { "sim": "sim-a", "place": null, "refusals": [] },
                "target": {
                    "sim": "sim-b",
                    "online": true,
                    "chat": [
                        {
                            "at_ms": NOW_MS,
                            "channel": ChatChannel::Global.wire(),
                            "body": "a first line",
                            "recipient": "",
                        },
                        {
                            "at_ms": NOW_MS + 1_000,
                            "channel": ChatChannel::Global.wire(),
                            "body": "a second line",
                            "recipient": "",
                        },
                    ],
                    "place": null,
                    "refusals": [],
                },
            })
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Deliver { .. })),
            "retail answers no report"
        );
    }

    #[test]
    fn a_report_of_an_offline_player_has_no_target_sim() {
        let mut world = world();
        join(&mut world, 1, "Ann", "sim-a");
        let effects = call(
            &mut world,
            1,
            "sim-a",
            REPORT_PLAYER_TYPE_INDEX,
            &report_args(3),
            NOW_MS,
        );
        let [pending]: [PendingReport; 1] = reports(&effects).try_into().expect("one report");
        assert_eq!(pending.target_sim, None);
        assert_eq!(pending.report.proof[TARGET]["online"], false);
        assert_eq!(pending.report.proof[TARGET]["chat"], json!([]));
    }

    #[test]
    fn only_the_last_chat_lines_are_kept() {
        let mut chat = RecentChat::default();
        for at_ms in 0..=CHAT_LINES_KEPT as u64 {
            chat.note(ChatLine {
                at_ms,
                channel: 0,
                body: at_ms.to_string(),
                recipient: String::new(),
            });
        }
        let kept = chat.to_proof();
        let kept = kept.as_array().expect("lines");
        assert_eq!(kept.len(), CHAT_LINES_KEPT);
        assert_eq!(kept[0]["at_ms"], 1, "the oldest line went");
        assert_eq!(kept[CHAT_LINES_KEPT - 1]["at_ms"], CHAT_LINES_KEPT as u64);
    }

    #[test]
    fn reports_over_the_limit_are_not_stored_and_get_no_answer() {
        let mut world = world();
        join(&mut world, 1, "Ann", "sim-a");
        let report_at = |world: &mut SocialWorld, now_ms: u64| {
            call(
                world,
                1,
                "sim-a",
                REPORT_PLAYER_TYPE_INDEX,
                &report_args(2),
                now_ms,
            )
        };
        let mut taken = 0;
        for count in 0..REPORTS_PER_WINDOW as u64 {
            taken += reports(&report_at(&mut world, NOW_MS + count * REPORT_MIN_GAP_MS)).len();
        }
        assert_eq!(taken, REPORTS_PER_WINDOW);
        let after = NOW_MS + REPORTS_PER_WINDOW as u64 * REPORT_MIN_GAP_MS;
        assert!(report_at(&mut world, after).is_empty(), "over the limit");
        assert!(
            report_at(&mut world, after + 1).is_empty(),
            "too soon after a report"
        );
        assert_eq!(
            reports(&report_at(&mut world, NOW_MS + REPORT_WINDOW_MS)).len(),
            1,
            "the first report left the window"
        );
    }

    #[test]
    fn the_sims_answers_fill_the_places_and_the_refusals() {
        let mut world = world();
        join(&mut world, 1, "Ann", "sim-a");
        join(&mut world, 2, "Bob", "sim-a");
        let effects = call(
            &mut world,
            1,
            "sim-a",
            REPORT_PLAYER_TYPE_INDEX,
            &report_args(2),
            NOW_MS,
        );
        let [pending]: [PendingReport; 1] = reports(&effects).try_into().expect("one report");
        let place = ReportPlace {
            level: "newworld_vitaeeterna".to_owned(),
            position: [1.0, 2.0, 3.0],
        };
        let refusal = ReportRefusal {
            at_unix_ms: NOW_MS - 1,
            source: "move".to_owned(),
            reason: "teleport".to_owned(),
            position: [4.0, 5.0, 6.0],
        };
        let report = pending.finish(
            None,
            Some(ReportProofAnswer {
                place: Some(place),
                refusals: vec![refusal],
            }),
        );
        assert_eq!(report.proof[REPORTER][PLACE], Value::Null, "no answer");
        assert_eq!(report.proof[REPORTER][REFUSALS], json!([]));
        assert_eq!(
            report.proof[TARGET][PLACE],
            json!({ "level": "newworld_vitaeeterna", "position": [1.0, 2.0, 3.0] })
        );
        assert_eq!(
            report.proof[TARGET][REFUSALS],
            json!([{
                "at_unix_ms": NOW_MS - 1,
                "source": "move",
                "reason": "teleport",
                "position": [4.0, 5.0, 6.0],
            }])
        );
        assert_eq!(
            report.proof[TARGET]["online"], true,
            "the service's part stays"
        );
    }
}
