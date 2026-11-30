// SPDX-License-Identifier: AGPL-3.0-or-later
//! The daily economy check (anti-cheat notes 2026-11-28): the director, one per world, stores
//! the world's total coins and item units once a day ([`nw_db::check_economy_day`]); a jump from
//! the day before writes a world audit row and a warn line, so staff look for a dupe.

use std::time::Duration;

use nw_common::time::unix_ms;
use nw_db::{JumpRule, PgPool, ReasonJump, check_economy_day};

/// Time between two checks: the first check of a UTC day stores it, the others of that day do
/// nothing, so a director that starts late in a day still stores it.
pub const ECONOMY_CHECK_INTERVAL: Duration = Duration::from_secs(3_600);
/// What a jump of the daily totals is. Inferred (no retail world totals exist in the captures):
/// a rise of more than half of the day before, and more than the floors, so a young world with
/// few players does not jump on its first sales. The coin floor is about six times the largest
/// rise of one player's wallet in an hour of the retail captures (1,616,168 hundredths of a
/// coin, `arvaysa_gorgon_raid_3`; probe `walletrate` of the tools repository).
pub const JUMP_RULE: JumpRule = JumpRule {
    share: 0.5,
    min_coins: 10_000_000,
    min_items: 100_000,
};
/// Metric: daily economy checks that failed.
pub const METRIC_FAILED_ECONOMY_CHECKS: &str = "director_economy_check_failed_total";
/// Metric: daily totals that jumped.
pub const METRIC_ECONOMY_JUMPS: &str = "director_economy_jumps_total";
/// Metric: reasons whose daily gains jumped.
pub const METRIC_ECONOMY_REASON_JUMPS: &str = "director_economy_reason_jumps_total";

/// Counts and warns of each reason of `jumps`: the reason a dupe or an exploit runs through.
/// Gives how many it warned of.
pub fn warn_reason_jumps(jumps: &[ReasonJump]) -> usize {
    for jump in jumps {
        metrics::counter!(METRIC_ECONOMY_REASON_JUMPS).increment(1);
        tracing::warn!(
            kind = %jump.kind,
            reason = %jump.reason,
            before = jump.before,
            gained = jump.gained,
            "the world's daily gains of one reason jumped: look at that system"
        );
    }
    jumps.len()
}

/// Checks the economy of `world` every `interval`, until the runtime stops.
pub async fn check_economy(world: PgPool, interval: Duration) {
    let mut timer = tokio::time::interval(interval);
    loop {
        timer.tick().await;
        check_once(&world, unix_ms()).await;
    }
}

/// Stores the day of `now_ms` when it has no row yet, and warns of a jump of the totals and of
/// each reason whose gains jumped (world migration 0054).
pub async fn check_once(world: &PgPool, now_ms: u64) {
    let checked = check_economy_day(world, now_ms, &JUMP_RULE).await;
    if let Ok(Some(day)) = &checked {
        warn_reason_jumps(&day.reason_jumps);
    }
    match checked {
        Ok(Some(day)) if day.jumped => {
            metrics::counter!(METRIC_ECONOMY_JUMPS).increment(1);
            tracing::warn!(
                coins = day.totals.coins,
                items = day.totals.items,
                previous = ?day.previous,
                "the world's daily coin or item totals jumped: look for a dupe"
            );
        }
        Ok(Some(day)) => {
            tracing::info!(
                coins = day.totals.coins,
                items = day.totals.items,
                "daily economy totals stored"
            );
        }
        Ok(None) => {}
        Err(error) => {
            metrics::counter!(METRIC_FAILED_ECONOMY_CHECKS).increment(1);
            tracing::warn!(%error, "daily economy check failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_reason_jump_is_warned_of() {
        let jump = |reason: &str| ReasonJump {
            kind: "coins".to_owned(),
            reason: reason.to_owned(),
            before: 1_000,
            gained: 40_000_000,
        };
        assert_eq!(warn_reason_jumps(&[jump("loot"), jump("trade")]), 2);
        assert_eq!(warn_reason_jumps(&[]), 0);
    }
}
