// SPDX-License-Identifier: AGPL-3.0-or-later
//! The audit log of the world (world migration 0050): the GM commands that the sims run and
//! the flags of players whose refused actions look like a cheat. It has the shape of the
//! global admin audit ([`crate::AuditEntry`]), with the kind, the character and the sim.

use sqlx::PgPool;
use uuid::Uuid;

use crate::error::DbError;
use crate::progression::to_column;

/// Milliseconds per second, for the row time.
const MS_PER_SECOND: f64 = 1_000.0;

/// What a row of the world audit log records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorldAuditKind {
    /// A GM command that a sim ran.
    GmCommand,
    /// A flag of a player whose refused actions look like a cheat.
    Suspect,
    /// A jump of the world's daily coin or item totals (world migration 0052); it names no
    /// player.
    Economy,
}

impl WorldAuditKind {
    /// The stored name (the `world_audit_kind` check).
    pub const fn name(self) -> &'static str {
        match self {
            Self::GmCommand => "gm_command",
            Self::Suspect => "suspect",
            Self::Economy => "economy",
        }
    }
}

/// A new row of the world audit log.
#[derive(Debug, Clone, PartialEq)]
pub struct WorldAuditEntry {
    /// What the row records.
    pub kind: WorldAuditKind,
    /// When it happened, Unix time in milliseconds.
    pub at_unix_ms: u64,
    /// The account of the player.
    pub account: Uuid,
    /// The character of the player.
    pub character: Uuid,
    /// The GM command word, or the source of the refusals of a flag.
    pub command: String,
    /// The words after the command, or the reason of the refusal that made the flag.
    pub target: String,
    /// The values of the row.
    pub detail: serde_json::Value,
    /// `accepted`, `refused: <why>` or `flagged`.
    pub result: String,
}

/// Adds `entries` of sim `sim` to the world audit log in one transaction.
///
/// # Errors
///
/// Returns [`DbError::OutOfRange`] for a time its column cannot hold, and [`DbError::Database`]
/// when a query fails; then no row is stored.
pub async fn insert_world_audit(
    world: &PgPool,
    sim: &str,
    entries: &[WorldAuditEntry],
) -> Result<(), DbError> {
    let mut transaction = world.begin().await?;
    for entry in entries {
        sqlx::query(
            "INSERT INTO world_audit \
             (at, kind, sim, account_id, character_id, command, target, detail, result) \
             VALUES (to_timestamp($1::double precision / $2), $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(to_column(entry.at_unix_ms, "world audit time")?)
        .bind(MS_PER_SECOND)
        .bind(entry.kind.name())
        .bind(sim)
        .bind(entry.account)
        .bind(entry.character)
        .bind(&entry.command)
        .bind(&entry.target)
        .bind(&entry.detail)
        .bind(&entry.result)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

#[cfg(all(test, feature = "infra"))]
mod infra_tests {
    use super::*;
    use crate::migrate::WORLD_MIGRATOR;
    use crate::test_db::with_test_schema;

    const SIM: &str = "sim-test";
    const AT_UNIX_MS: u64 = 1_795_000_000_123;
    const ACCOUNT: Uuid = Uuid::from_u128(7);
    const CHARACTER: Uuid = Uuid::from_u128(8);

    /// A stored row: kind, sim, account, character, command, target, detail, result, time (ms).
    type StoredRow = (
        String,
        String,
        Uuid,
        Uuid,
        String,
        String,
        serde_json::Value,
        String,
        i64,
    );

    fn entry(kind: WorldAuditKind, command: &str, result: &str) -> WorldAuditEntry {
        WorldAuditEntry {
            kind,
            at_unix_ms: AT_UNIX_MS,
            account: ACCOUNT,
            character: CHARACTER,
            command: command.to_owned(),
            target: "too_fast".to_owned(),
            detail: serde_json::json!({ "score": 30.5 }),
            result: result.to_owned(),
        }
    }

    #[tokio::test]
    async fn the_migration_applies_and_rows_of_each_kind_are_stored_in_order() {
        let rows: Vec<StoredRow> = with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            insert_world_audit(
                pool,
                SIM,
                &[
                    entry(WorldAuditKind::GmCommand, "level", "accepted"),
                    entry(WorldAuditKind::Suspect, "move", "flagged"),
                ],
            )
            .await
            .expect("insert");
            sqlx::query_as(
                "SELECT kind, sim, account_id, character_id, command, target, detail, result, \
                 CAST(EXTRACT(EPOCH FROM at) * 1000 AS BIGINT) FROM world_audit ORDER BY id",
            )
            .fetch_all(pool)
            .await
            .expect("rows")
        })
        .await;
        assert_eq!(rows.len(), 2);
        let (kind, sim, account, character, command, _, detail, result, at) = &rows[0];
        assert_eq!(
            (
                kind.as_str(),
                sim.as_str(),
                command.as_str(),
                result.as_str()
            ),
            ("gm_command", SIM, "level", "accepted")
        );
        assert_eq!((*account, *character), (ACCOUNT, CHARACTER));
        assert_eq!(detail["score"], 30.5);
        assert_eq!(*at, i64::try_from(AT_UNIX_MS).expect("time"));
        assert_eq!(rows[1].0, "suspect");
        assert_eq!(rows[1].7, "flagged");
    }

    #[tokio::test]
    async fn a_kind_the_check_does_not_know_is_refused() {
        let refused = with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            sqlx::query(
                "INSERT INTO world_audit \
                 (at, kind, sim, account_id, character_id, command, target, detail, result) \
                 VALUES (now(), 'gold', $1, $2, $3, 'x', 'y', '{}'::jsonb, 'z')",
            )
            .bind(SIM)
            .bind(ACCOUNT)
            .bind(CHARACTER)
            .execute(pool)
            .await
            .is_err()
        })
        .await;
        assert!(refused, "a kind that no migration added is refused");
    }
}
