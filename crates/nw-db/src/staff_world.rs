// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the admin site's staff pages read in a world database: the player reports with their
//! proof (world migrations 0014 and 0051), the world audit log (world migration 0050) and the
//! economy audit (world migration 0016). It also takes coins and items from a saved character
//! that is offline, for a staff rollback.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::WorldAuditKind;
use crate::error::DbError;
use crate::items::SavedItemRolls;
use crate::progression::{from_column, to_column};

/// `character_item.place` of a bag item (as in [`crate::items`]).
const PLACE_BAG: i16 = 1;

/// The columns of a [`PlayerReportRow`], in its order.
const REPORT_COLUMNS: &str = "report_id, \
     CAST(EXTRACT(EPOCH FROM created_at) * 1000 AS BIGINT), reporter_id, reported_id, \
     reported_name, reason, category, comment, detail, locale, proof";
/// The columns of a [`WorldAuditRow`], in its order.
const WORLD_AUDIT_COLUMNS: &str = "id, CAST(EXTRACT(EPOCH FROM at) * 1000 AS BIGINT), kind, \
     sim, account_id, character_id, command, target, detail, result";
/// The columns of an [`EconomyRow`], in its order.
const ECONOMY_COLUMNS: &str = "audit_id, CAST(EXTRACT(EPOCH FROM at) * 1000 AS BIGINT), kind, \
     character_id, other_character_id, contract_id, coins, item_id, quantity, gear_score, \
     durability, perks, bound, dye, appearance, skin_dye";

/// One player report with its proof.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayerReportRow {
    /// The report id, rising.
    pub id: i64,
    /// When it was made, Unix time in milliseconds.
    pub at_unix_ms: i64,
    /// The reporting character.
    pub reporter: Uuid,
    /// The reported character.
    pub reported: Uuid,
    /// The reported name as the client sent it.
    pub reported_name: String,
    /// The client's reason value.
    pub reason: i64,
    /// The client's category value.
    pub category: i64,
    /// The reporter's comment.
    pub comment: String,
    /// The second text.
    pub detail: String,
    /// The reporter's locale.
    pub locale: String,
    /// What the server saved about the reported player at the report.
    pub proof: serde_json::Value,
}

/// A report row as the query gives it.
type ReportRecord = (
    i64,
    i64,
    Uuid,
    Uuid,
    String,
    i64,
    i64,
    String,
    String,
    String,
    serde_json::Value,
);

impl PlayerReportRow {
    fn of(
        (
            id,
            at_unix_ms,
            reporter,
            reported,
            reported_name,
            reason,
            category,
            comment,
            detail,
            locale,
            proof,
        ): ReportRecord,
    ) -> Self {
        Self {
            id,
            at_unix_ms,
            reporter,
            reported,
            reported_name,
            reason,
            category,
            comment,
            detail,
            locale,
            proof,
        }
    }
}

/// Which reports a list holds by their staff state (the closed reports are in the global
/// database, [`crate::report_reviews`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportState {
    /// Every report.
    All,
    /// The reports not among these closed ids.
    Open(Vec<i64>),
    /// The reports among these closed ids.
    Closed(Vec<i64>),
}

/// What a list of reports holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportQuery {
    /// The staff state.
    pub state: ReportState,
    /// Only this client reason value.
    pub reason: Option<u32>,
    /// Only reports of this character.
    pub reported: Option<Uuid>,
    /// Only reports older than this id (the next page).
    pub before_id: Option<i64>,
    /// Most rows.
    pub limit: i64,
}

/// The reports of `query`, newest first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn player_reports(
    world: &PgPool,
    query: &ReportQuery,
) -> Result<Vec<PlayerReportRow>, DbError> {
    let (ids, wanted) = match &query.state {
        ReportState::All => (None, true),
        ReportState::Open(closed) => (Some(closed.as_slice()), false),
        ReportState::Closed(closed) => (Some(closed.as_slice()), true),
    };
    let rows: Vec<ReportRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {REPORT_COLUMNS} FROM player_report \
         WHERE ($1::bigint[] IS NULL OR (report_id = ANY($1)) = $2) \
         AND ($3::bigint IS NULL OR reason = $3) \
         AND ($4::uuid IS NULL OR reported_id = $4) \
         AND ($5::bigint IS NULL OR report_id < $5) \
         ORDER BY report_id DESC LIMIT $6"
    )))
    .bind(ids)
    .bind(wanted)
    .bind(query.reason.map(i64::from))
    .bind(query.reported)
    .bind(query.before_id)
    .bind(query.limit)
    .fetch_all(world)
    .await?;
    Ok(rows.into_iter().map(PlayerReportRow::of).collect())
}

/// One report with its proof.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn player_report(world: &PgPool, id: i64) -> Result<Option<PlayerReportRow>, DbError> {
    let row: Option<ReportRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {REPORT_COLUMNS} FROM player_report WHERE report_id = $1"
    )))
    .bind(id)
    .fetch_optional(world)
    .await?;
    Ok(row.map(PlayerReportRow::of))
}

/// One stored row of the world audit log.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorldAuditRow {
    /// Row id, rising.
    pub id: i64,
    /// When it happened, Unix time in milliseconds.
    pub at_unix_ms: i64,
    /// `gm_command`, `suspect` or `economy` ([`WorldAuditKind::name`]).
    pub kind: String,
    /// The sim that wrote it.
    pub sim: String,
    /// The account of the player; `None` for an `economy` row, which names no player.
    pub account: Option<Uuid>,
    /// The character of the player; `None` for an `economy` row.
    pub character: Option<Uuid>,
    /// The GM command word, or the source of the refusals of a flag.
    pub command: String,
    /// The words after the command, or the reason of the refusal that made the flag.
    pub target: String,
    /// The values of the row.
    pub detail: serde_json::Value,
    /// `accepted`, `refused: <why>` or `flagged`.
    pub result: String,
}

/// A world audit row as the query gives it.
type WorldAuditRecord = (
    i64,
    i64,
    String,
    String,
    Option<Uuid>,
    Option<Uuid>,
    String,
    String,
    serde_json::Value,
    String,
);

impl WorldAuditRow {
    fn of(
        (id, at_unix_ms, kind, sim, account, character, command, target, detail, result): WorldAuditRecord,
    ) -> Self {
        Self {
            id,
            at_unix_ms,
            kind,
            sim,
            account,
            character,
            command,
            target,
            detail,
            result,
        }
    }
}

/// What a list of world audit rows holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorldAuditQuery {
    /// Only rows of this kind.
    pub kind: Option<WorldAuditKind>,
    /// Only rows of this character.
    pub character: Option<Uuid>,
    /// Only rows of this account.
    pub account: Option<Uuid>,
    /// Only rows older than this id (the next page).
    pub before_id: Option<i64>,
    /// Most rows.
    pub limit: i64,
}

/// The world audit rows of `query`, newest first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn world_audit_rows(
    world: &PgPool,
    query: &WorldAuditQuery,
) -> Result<Vec<WorldAuditRow>, DbError> {
    let rows: Vec<WorldAuditRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {WORLD_AUDIT_COLUMNS} FROM world_audit \
         WHERE ($1::text IS NULL OR kind = $1) \
         AND ($2::uuid IS NULL OR character_id = $2) \
         AND ($3::uuid IS NULL OR account_id = $3) \
         AND ($4::bigint IS NULL OR id < $4) \
         ORDER BY id DESC LIMIT $5"
    )))
    .bind(query.kind.map(WorldAuditKind::name))
    .bind(query.character)
    .bind(query.account)
    .bind(query.before_id)
    .bind(query.limit)
    .fetch_all(world)
    .await?;
    Ok(rows.into_iter().map(WorldAuditRow::of).collect())
}

/// One world audit row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn world_audit_row(world: &PgPool, id: i64) -> Result<Option<WorldAuditRow>, DbError> {
    let row: Option<WorldAuditRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {WORLD_AUDIT_COLUMNS} FROM world_audit WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(world)
    .await?;
    Ok(row.map(WorldAuditRow::of))
}

/// One row of the economy audit: a change of a character's coins or items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EconomyRow {
    /// Row id, rising.
    pub id: i64,
    /// When, Unix time in milliseconds.
    pub at_unix_ms: i64,
    /// What made the change (`player_trade`, `trading_post_buy`, ...).
    pub kind: String,
    /// The character whose coins or items changed.
    pub character: Uuid,
    /// The other character of a trade or an order.
    pub other: Option<Uuid>,
    /// The trading post order.
    pub contract: Option<Uuid>,
    /// The change of the character's coins, hundredths (below 0: it lost them).
    pub coins: i64,
    /// The item.
    pub item: Option<String>,
    /// The change of the character's count of the item (below 0: it lost them).
    pub quantity: i32,
    /// The stack's own values (world migration 0053); the item's data values for a row stored
    /// before it.
    pub rolls: SavedItemRolls,
}

/// An economy row as the query gives it.
type EconomyRecord = (
    i64,
    i64,
    String,
    Uuid,
    Option<Uuid>,
    Option<Uuid>,
    i64,
    Option<String>,
    i32,
    Option<i32>,
    Option<i32>,
    Option<Vec<String>>,
    Option<bool>,
    Vec<i16>,
    i64,
    Vec<i16>,
);

impl EconomyRow {
    fn of(
        (
            id,
            at_unix_ms,
            kind,
            character,
            other,
            contract,
            coins,
            item,
            quantity,
            gear_score,
            durability,
            perks,
            bound,
            dye,
            appearance,
            skin_dye,
        ): EconomyRecord,
    ) -> Self {
        Self {
            rolls: SavedItemRolls::of_columns((
                gear_score, durability, perks, bound, dye, appearance, skin_dye,
            )),
            id,
            at_unix_ms,
            kind,
            character,
            other,
            contract,
            coins,
            item,
            quantity,
        }
    }
}

/// The economy rows of `character` (its own rows and the rows where it is the other side),
/// newest first: at most `limit`, older than `before_id` when it is set.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn economy_rows(
    world: &PgPool,
    character: Uuid,
    before_id: Option<i64>,
    limit: i64,
) -> Result<Vec<EconomyRow>, DbError> {
    let rows: Vec<EconomyRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ECONOMY_COLUMNS} FROM economy_audit \
         WHERE (character_id = $1 OR other_character_id = $1) \
         AND ($2::bigint IS NULL OR audit_id < $2) ORDER BY audit_id DESC LIMIT $3"
    )))
    .bind(character)
    .bind(before_id)
    .bind(limit)
    .fetch_all(world)
    .await?;
    Ok(rows.into_iter().map(EconomyRow::of).collect())
}

/// The economy rows with the ids `ids`, ascending; an unknown id has no row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn economy_rows_by_id(world: &PgPool, ids: &[i64]) -> Result<Vec<EconomyRow>, DbError> {
    let rows: Vec<EconomyRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ECONOMY_COLUMNS} FROM economy_audit WHERE audit_id = ANY($1) ORDER BY audit_id"
    )))
    .bind(ids)
    .fetch_all(world)
    .await?;
    Ok(rows.into_iter().map(EconomyRow::of).collect())
}

/// What a take from a saved character did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedTake {
    /// The coins and items are gone.
    Taken,
    /// The world has no such character.
    NoSuchCharacter,
    /// The character holds fewer coins than the take: nothing changed.
    TooFewCoins {
        /// The coins it holds, hundredths.
        held: u64,
    },
    /// The character's bag holds fewer of an item than the take: nothing changed.
    TooFewItems {
        /// The item.
        item: String,
        /// How many its bag holds.
        held: u32,
    },
}

/// Takes `coins` (hundredths) and `items` (item id, count) from the saved coins and bag of
/// `character`, all or nothing. This is the offline side of a staff rollback; a character on a
/// sim changes through its sim. The rule is the one of the sim: coins never go below 0 (a take
/// of more than the character holds is refused), and an item is taken from the bag stacks in
/// slot order, any case of its id, emptying the stacks it uses up.
///
/// # Errors
///
/// Returns [`DbError::OutOfRange`] for a count the columns cannot hold, and
/// [`DbError::Database`] when a query fails; then nothing changed.
pub async fn take_saved_goods(
    world: &PgPool,
    character: Uuid,
    coins: u64,
    items: &[(String, u32)],
) -> Result<SavedTake, DbError> {
    let mut transaction = world.begin().await?;
    let held: Option<(i64,)> =
        sqlx::query_as("SELECT coins FROM player_character WHERE character_id = $1 FOR UPDATE")
            .bind(character)
            .fetch_optional(&mut *transaction)
            .await?;
    let Some((held,)) = held else {
        return Ok(SavedTake::NoSuchCharacter);
    };
    let held: u64 = from_column(held, "coins")?;
    if held < coins {
        return Ok(SavedTake::TooFewCoins { held });
    }
    sqlx::query("UPDATE player_character SET coins = coins - $2 WHERE character_id = $1")
        .bind(character)
        .bind(to_column(coins, "coins")?)
        .execute(&mut *transaction)
        .await?;
    for (item, quantity) in items {
        let stacks: Vec<(i32, i32)> = sqlx::query_as(
            "SELECT slot, quantity FROM character_item WHERE character_id = $1 AND place = $2 \
             AND lower(item_id) = lower($3) ORDER BY slot FOR UPDATE",
        )
        .bind(character)
        .bind(PLACE_BAG)
        .bind(item)
        .fetch_all(&mut *transaction)
        .await?;
        let in_bag: i64 = stacks.iter().map(|(_, count)| i64::from(*count)).sum();
        if in_bag < i64::from(*quantity) {
            return Ok(SavedTake::TooFewItems {
                item: item.clone(),
                held: u32::try_from(in_bag).unwrap_or(u32::MAX),
            });
        }
        let mut left = i64::from(*quantity);
        for (slot, count) in stacks {
            if left == 0 {
                break;
            }
            let count = i64::from(count);
            if left >= count {
                sqlx::query(
                    "DELETE FROM character_item \
                     WHERE character_id = $1 AND place = $2 AND slot = $3",
                )
                .bind(character)
                .bind(PLACE_BAG)
                .bind(slot)
                .execute(&mut *transaction)
                .await?;
                left -= count;
            } else {
                sqlx::query(
                    "UPDATE character_item SET quantity = quantity - $4 \
                     WHERE character_id = $1 AND place = $2 AND slot = $3",
                )
                .bind(character)
                .bind(PLACE_BAG)
                .bind(slot)
                .bind(i32::try_from(left).map_err(|_| DbError::OutOfRange { field: "quantity" })?)
                .execute(&mut *transaction)
                .await?;
                left = 0;
            }
        }
    }
    transaction.commit().await?;
    Ok(SavedTake::Taken)
}

#[cfg(all(test, feature = "infra"))]
mod infra_tests {
    use super::*;
    use crate::items::{SavedItem, SavedItemRolls, SavedPlace, save_character_items};
    use crate::migrate::WORLD_MIGRATOR;
    use crate::test_db::with_test_schema;
    use crate::{
        NewCharacter, PlayerReport, WorldAuditEntry, insert_character, insert_player_report,
        insert_world_audit,
    };

    const ACCOUNT: Uuid = Uuid::from_u128(70);
    const REPORTER: Uuid = Uuid::from_u128(71);
    const REPORTED: Uuid = Uuid::from_u128(72);
    const OTHER: Uuid = Uuid::from_u128(73);
    const SIM: &str = "sim-test";
    const AT_UNIX_MS: u64 = 1_795_000_000_000;
    const PAGE: i64 = 10;
    const ORE: &str = "OreT1";
    /// Coins of the saved character, hundredths.
    const START_COINS: i64 = 5_000;
    const STACK: u32 = 3;

    async fn character(pool: &PgPool, id: Uuid, name: &str) {
        insert_character(
            pool,
            &NewCharacter {
                id,
                account_id: ACCOUNT,
                name: name.to_owned(),
                appearance: serde_json::json!({}),
            },
        )
        .await
        .expect("character");
    }

    fn report(reason: u32) -> PlayerReport {
        PlayerReport {
            reporter: REPORTER,
            reported: REPORTED,
            reported_name: "Quickfoot".to_owned(),
            reason,
            category: 1,
            comment: "too fast".to_owned(),
            detail: String::new(),
            locale: "en-us".to_owned(),
            proof: serde_json::json!({}),
        }
    }

    #[tokio::test]
    async fn reports_filter_by_state_reason_and_target_with_their_proof() {
        let (all, open, closed, by_reason, one) = with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            character(pool, REPORTER, "Reporter").await;
            for reason in [1, 2, 2] {
                insert_player_report(pool, &report(reason))
                    .await
                    .expect("report");
            }
            sqlx::query("UPDATE player_report SET proof = '{\"chat\": [\"hi\"]}' WHERE reason = 1")
                .execute(pool)
                .await
                .expect("proof");
            let query = |state| ReportQuery {
                state,
                reason: None,
                reported: Some(REPORTED),
                before_id: None,
                limit: PAGE,
            };
            let all = player_reports(pool, &query(ReportState::All))
                .await
                .expect("all");
            let first = all.last().expect("first").id;
            let open = player_reports(pool, &query(ReportState::Open(vec![first])))
                .await
                .expect("open");
            let closed = player_reports(pool, &query(ReportState::Closed(vec![first])))
                .await
                .expect("closed");
            let by_reason = player_reports(
                pool,
                &ReportQuery {
                    reason: Some(2),
                    ..query(ReportState::All)
                },
            )
            .await
            .expect("reason");
            let one = player_report(pool, first).await.expect("one");
            (all, open, closed, by_reason, one)
        })
        .await;
        assert_eq!(all.len(), 3);
        assert!(all[0].id > all[1].id, "newest first");
        assert_eq!(open.len(), 2);
        assert_eq!(closed.len(), 1);
        assert_eq!(by_reason.len(), 2);
        let one = one.expect("row");
        assert_eq!(one.proof["chat"][0], "hi");
        assert_eq!(one.reported, REPORTED);
        assert_eq!(all[0].proof, serde_json::json!({}), "the default proof");
    }

    #[tokio::test]
    async fn world_audit_rows_filter_by_kind_and_character() {
        let (suspects, of_other, one) = with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            let entry = |kind, character| WorldAuditEntry {
                kind,
                at_unix_ms: AT_UNIX_MS,
                account: ACCOUNT,
                character,
                command: "move".to_owned(),
                target: "too_fast".to_owned(),
                detail: serde_json::json!({ "score": 12 }),
                result: "flagged".to_owned(),
            };
            insert_world_audit(
                pool,
                SIM,
                &[
                    entry(WorldAuditKind::Suspect, REPORTED),
                    entry(WorldAuditKind::GmCommand, REPORTED),
                    entry(WorldAuditKind::Suspect, OTHER),
                ],
            )
            .await
            .expect("insert");
            let query = WorldAuditQuery {
                kind: Some(WorldAuditKind::Suspect),
                character: None,
                account: None,
                before_id: None,
                limit: PAGE,
            };
            let suspects = world_audit_rows(pool, &query).await.expect("suspects");
            let of_other = world_audit_rows(
                pool,
                &WorldAuditQuery {
                    character: Some(OTHER),
                    kind: None,
                    ..query
                },
            )
            .await
            .expect("other");
            let one = world_audit_row(pool, suspects[0].id).await.expect("one");
            (suspects, of_other, one)
        })
        .await;
        assert_eq!(suspects.len(), 2);
        assert!(suspects.iter().all(|row| row.kind == "suspect"));
        assert_eq!(of_other.len(), 1);
        let one = one.expect("row");
        assert_eq!(
            (one.sim.as_str(), one.detail["score"].clone()),
            (SIM, 12.into())
        );
        assert_eq!(one.at_unix_ms, i64::try_from(AT_UNIX_MS).expect("ms"));
    }

    #[tokio::test]
    async fn economy_rows_hold_both_sides_of_a_trade() {
        let (rows, by_id) = with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            for (character, other, coins) in [(OTHER, Some(REPORTED), -100), (REPORTED, None, 50)] {
                sqlx::query(
                    "INSERT INTO economy_audit (kind, character_id, other_character_id, coins) \
                     VALUES ('player_trade', $1, $2, $3)",
                )
                .bind(character)
                .bind(other)
                .bind(coins)
                .execute(pool)
                .await
                .expect("row");
            }
            let rows = economy_rows(pool, REPORTED, None, PAGE)
                .await
                .expect("rows");
            let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
            let by_id = economy_rows_by_id(pool, &ids).await.expect("by id");
            (rows, by_id)
        })
        .await;
        assert_eq!(
            rows.len(),
            2,
            "its own row and the row where it is the other"
        );
        assert!(rows[0].id > rows[1].id);
        assert!(by_id[0].id < by_id[1].id, "by id ascending");
        assert_eq!(by_id[0].other, Some(REPORTED));
    }

    fn ore(slot: u16, quantity: u32) -> SavedItem {
        SavedItem {
            item_id: ORE.to_owned(),
            quantity,
            place: SavedPlace::Bag(slot),
            instance: Some(Uuid::new_v4()),
            locked: false,
            rolls: SavedItemRolls::default(),
        }
    }

    #[tokio::test]
    async fn a_take_from_a_saved_character_is_all_or_nothing() {
        let (too_many, coins_short, taken, left, unknown) = with_test_schema(async |pool| {
            WORLD_MIGRATOR.run(pool).await.expect("migrate");
            character(pool, REPORTED, "Quickfoot").await;
            sqlx::query("UPDATE player_character SET coins = $2 WHERE character_id = $1")
                .bind(REPORTED)
                .bind(START_COINS)
                .execute(pool)
                .await
                .expect("coins");
            save_character_items(
                pool,
                REPORTED,
                &[ore(0, STACK), ore(1, STACK)],
                &crate::SavedInventory::default(),
                AT_UNIX_MS,
            )
            .await
            .expect("items");
            let too_many = take_saved_goods(pool, REPORTED, 1, &[(ORE.to_owned(), 7)])
                .await
                .expect("too many");
            let coins_short = take_saved_goods(pool, REPORTED, 9_999, &[])
                .await
                .expect("coins short");
            let taken = take_saved_goods(pool, REPORTED, 1_000, &[("oret1".to_owned(), 4)])
                .await
                .expect("take");
            let left: (i64, Vec<(i32, i32)>) = (
                sqlx::query_scalar("SELECT coins FROM player_character WHERE character_id = $1")
                    .bind(REPORTED)
                    .fetch_one(pool)
                    .await
                    .expect("coins"),
                sqlx::query_as(
                    "SELECT slot, quantity FROM character_item WHERE character_id = $1 \
                     ORDER BY slot",
                )
                .bind(REPORTED)
                .fetch_all(pool)
                .await
                .expect("items"),
            );
            let unknown = take_saved_goods(pool, Uuid::new_v4(), 0, &[])
                .await
                .expect("unknown");
            (too_many, coins_short, taken, left, unknown)
        })
        .await;
        assert_eq!(
            too_many,
            SavedTake::TooFewItems {
                item: ORE.to_owned(),
                held: STACK * 2
            }
        );
        assert_eq!(
            coins_short,
            SavedTake::TooFewCoins {
                held: u64::try_from(START_COINS).expect("coins")
            }
        );
        assert_eq!(taken, SavedTake::Taken);
        assert_eq!(
            left.0,
            START_COINS - 1_000,
            "a refused take changed nothing"
        );
        assert_eq!(
            left.1,
            [(1, 2)],
            "the first stack is gone, one of the second"
        );
        assert_eq!(unknown, SavedTake::NoSuchCharacter);
    }
}
