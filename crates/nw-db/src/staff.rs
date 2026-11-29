// SPDX-License-Identifier: AGPL-3.0-or-later
//! What staff actions keep in the global database (global migration 0011): temporary bans,
//! chat mutes and jails of an account, the reports staff closed, and the economy rows staff
//! rolled back. The admin site writes them; the world director reads the holds at a join.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::DbError;
use crate::progression::to_column;

/// Milliseconds per second, for the stored times.
const MS_PER_SECOND: f64 = 1_000.0;

/// A hold that staff put on an account for a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountHold {
    /// The account's players cannot chat.
    ChatMute,
    /// The account's players stay in the jail.
    Jail,
}

impl AccountHold {
    /// The statement that sets the end of this hold: `$1` the account, `$2` the end in Unix
    /// seconds or NULL, `$3` [`MS_PER_SECOND`].
    const fn update(self) -> &'static str {
        match self {
            Self::ChatMute => {
                "UPDATE account SET chat_muted_until = to_timestamp($2::double precision / $3) \
                 WHERE account_id = $1"
            }
            Self::Jail => {
                "UPDATE account SET jailed_until = to_timestamp($2::double precision / $3) \
                 WHERE account_id = $1"
            }
        }
    }
}

/// The holds of an account that have not ended yet, as Unix times in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct AccountHolds {
    /// The end of its chat mute.
    pub chat_muted_until_unix_ms: Option<u64>,
    /// The end of its jail.
    pub jailed_until_unix_ms: Option<u64>,
}

/// An end time in Unix milliseconds as its `double precision` statement value.
fn end_column(until_unix_ms: Option<u64>) -> Result<Option<i64>, DbError> {
    until_unix_ms
        .map(|until| to_column(until, "staff hold end"))
        .transpose()
}

/// Bans `account` until `until_unix_ms`. The permanent ban ([`crate::set_banned`]) is not
/// changed. Returns false when the account does not exist.
///
/// # Errors
///
/// Returns [`DbError::OutOfRange`] for a time the column cannot hold, and
/// [`DbError::Database`] when the query fails.
pub async fn ban_account_until(
    pool: &PgPool,
    account: Uuid,
    until_unix_ms: u64,
) -> Result<bool, DbError> {
    let done = sqlx::query(
        "UPDATE account SET banned_until = to_timestamp($2::double precision / $3) \
         WHERE account_id = $1",
    )
    .bind(account)
    .bind(to_column(until_unix_ms, "ban end")?)
    .bind(MS_PER_SECOND)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Sets the end of `hold` on `account` to `until_unix_ms`; `None` ends it now. Returns false
/// when the account does not exist.
///
/// # Errors
///
/// Returns [`DbError::OutOfRange`] for a time the column cannot hold, and
/// [`DbError::Database`] when the query fails.
pub async fn set_account_hold(
    pool: &PgPool,
    account: Uuid,
    hold: AccountHold,
    until_unix_ms: Option<u64>,
) -> Result<bool, DbError> {
    let done = sqlx::query(hold.update())
        .bind(account)
        .bind(end_column(until_unix_ms)?)
        .bind(MS_PER_SECOND)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The holds of `account` that end after now; no holds for an unknown account.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn account_holds(pool: &PgPool, account: Uuid) -> Result<AccountHolds, DbError> {
    let row: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT \
         CASE WHEN chat_muted_until > now() \
              THEN CAST(EXTRACT(EPOCH FROM chat_muted_until) * 1000 AS BIGINT) END, \
         CASE WHEN jailed_until > now() \
              THEN CAST(EXTRACT(EPOCH FROM jailed_until) * 1000 AS BIGINT) END \
         FROM account WHERE account_id = $1",
    )
    .bind(account)
    .fetch_optional(pool)
    .await?;
    let unsigned = |value: Option<i64>| value.and_then(|value| u64::try_from(value).ok());
    Ok(
        row.map_or_else(AccountHolds::default, |(muted, jailed)| AccountHolds {
            chat_muted_until_unix_ms: unsigned(muted),
            jailed_until_unix_ms: unsigned(jailed),
        }),
    )
}

/// A report that staff closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportReview {
    /// The report (world table `player_report`).
    pub report_id: i64,
    /// The staff account that closed it; `None` in local mode.
    pub closed_by: Option<Uuid>,
    /// When, Unix time in milliseconds.
    pub closed_at_unix_ms: i64,
    /// What staff did about it.
    pub outcome: String,
}

/// Closes report `report_id` of world `world` with `outcome`. Returns false when it was closed
/// before (the first close stays).
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails (an empty outcome included).
pub async fn close_report(
    pool: &PgPool,
    world: Uuid,
    report_id: i64,
    closed_by: Option<Uuid>,
    outcome: &str,
) -> Result<bool, DbError> {
    let done = sqlx::query(
        "INSERT INTO report_review (world_id, report_id, closed_by, outcome) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (world_id, report_id) DO NOTHING",
    )
    .bind(world)
    .bind(report_id)
    .bind(closed_by)
    .bind(outcome)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The closed reports of world `world`, newest close first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn report_reviews(pool: &PgPool, world: Uuid) -> Result<Vec<ReportReview>, DbError> {
    let rows: Vec<(i64, Option<Uuid>, i64, String)> = sqlx::query_as(
        "SELECT report_id, closed_by, CAST(EXTRACT(EPOCH FROM closed_at) * 1000 AS BIGINT), \
         outcome FROM report_review WHERE world_id = $1 ORDER BY closed_at DESC, report_id DESC",
    )
    .bind(world)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(report_id, closed_by, closed_at_unix_ms, outcome)| ReportReview {
                report_id,
                closed_by,
                closed_at_unix_ms,
                outcome,
            },
        )
        .collect())
}

/// Marks the economy rows `audit_ids` of world `world` as rolled back for `character` by
/// `by`, all or none. `Ok(Err(ids))` names the rows that were rolled back before; then no row
/// is marked.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a query fails; then no row is marked.
pub async fn claim_rollback(
    pool: &PgPool,
    world: Uuid,
    character: Uuid,
    audit_ids: &[i64],
    by: Option<Uuid>,
) -> Result<Result<(), Vec<i64>>, DbError> {
    let mut transaction = pool.begin().await?;
    let mut done_before = Vec::new();
    for audit_id in audit_ids {
        let inserted = sqlx::query(
            "INSERT INTO economy_rollback (world_id, audit_id, character_id, rolled_back_by) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (world_id, audit_id) DO NOTHING",
        )
        .bind(world)
        .bind(audit_id)
        .bind(character)
        .bind(by)
        .execute(&mut *transaction)
        .await?;
        if inserted.rows_affected() == 0 {
            done_before.push(*audit_id);
        }
    }
    if !done_before.is_empty() {
        transaction.rollback().await?;
        return Ok(Err(done_before));
    }
    transaction.commit().await?;
    Ok(Ok(()))
}

/// Takes back the marks of [`claim_rollback`] for `audit_ids` of world `world`: the rollback
/// they belong to did not happen.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn release_rollback(
    pool: &PgPool,
    world: Uuid,
    audit_ids: &[i64],
) -> Result<(), DbError> {
    sqlx::query("DELETE FROM economy_rollback WHERE world_id = $1 AND audit_id = ANY($2)")
        .bind(world)
        .bind(audit_ids)
        .execute(pool)
        .await?;
    Ok(())
}

/// Which of `audit_ids` of world `world` were rolled back, ascending.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn rolled_back(
    pool: &PgPool,
    world: Uuid,
    audit_ids: &[i64],
) -> Result<Vec<i64>, DbError> {
    let rows: Vec<(i64,)> = sqlx::query_as(
        "SELECT audit_id FROM economy_rollback WHERE world_id = $1 AND audit_id = ANY($2) \
         ORDER BY audit_id",
    )
    .bind(world)
    .bind(audit_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

#[cfg(all(test, feature = "infra"))]
mod infra_tests {
    use super::*;
    use crate::account::{account_by_id, create_password_account, set_banned};
    use crate::migrate::GLOBAL_MIGRATOR;
    use crate::test_db::with_test_schema;

    const USERNAME: &str = "staffcheck";
    const HASH: &str = "$argon2id$x";
    const WORLD: Uuid = Uuid::from_u128(40);
    const OTHER_WORLD: Uuid = Uuid::from_u128(41);
    const CHARACTER: Uuid = Uuid::from_u128(42);
    const REPORT: i64 = 7;
    /// An hour in milliseconds.
    const HOUR_MS: u64 = 3_600_000;
    /// A time in 2001, long past.
    const PAST_UNIX_MS: u64 = 1_000_000_000_000;

    fn in_an_hour() -> u64 {
        u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_millis(),
        )
        .expect("ms")
            + HOUR_MS
    }

    #[tokio::test]
    async fn a_temporary_ban_counts_until_it_ends_and_an_unban_ends_it() {
        let (during, past, unbanned) = with_test_schema(async |pool| {
            GLOBAL_MIGRATOR.run(pool).await.expect("migrate");
            let account = create_password_account(pool, USERNAME, HASH)
                .await
                .expect("create");
            assert!(
                ban_account_until(pool, account.id, in_an_hour())
                    .await
                    .expect("ban")
            );
            let during = account_by_id(pool, account.id).await.expect("load");
            ban_account_until(pool, account.id, PAST_UNIX_MS)
                .await
                .expect("ban in the past");
            let past = account_by_id(pool, account.id).await.expect("load");
            ban_account_until(pool, account.id, in_an_hour())
                .await
                .expect("ban again");
            set_banned(pool, account.id, false).await.expect("unban");
            let unbanned = account_by_id(pool, account.id).await.expect("load");
            (during, past, unbanned)
        })
        .await;
        assert!(during.expect("row").banned, "banned while the time runs");
        assert!(!past.expect("row").banned, "a ban that ended is no ban");
        assert!(
            !unbanned.expect("row").banned,
            "an unban ends a temporary ban too"
        );
    }

    #[tokio::test]
    async fn holds_are_read_until_they_end_and_can_be_lifted() {
        let (set, read, lifted, unknown) = with_test_schema(async |pool| {
            GLOBAL_MIGRATOR.run(pool).await.expect("migrate");
            let account = create_password_account(pool, USERNAME, HASH)
                .await
                .expect("create");
            let until = in_an_hour();
            let set = set_account_hold(pool, account.id, AccountHold::ChatMute, Some(until))
                .await
                .expect("mute");
            set_account_hold(pool, account.id, AccountHold::Jail, Some(PAST_UNIX_MS))
                .await
                .expect("old jail");
            let read = (account_holds(pool, account.id).await.expect("holds"), until);
            set_account_hold(pool, account.id, AccountHold::ChatMute, None)
                .await
                .expect("unmute");
            let lifted = account_holds(pool, account.id).await.expect("holds");
            let unknown = set_account_hold(pool, Uuid::new_v4(), AccountHold::Jail, None)
                .await
                .expect("unknown");
            (set, read, lifted, unknown)
        })
        .await;
        assert!(set);
        let (holds, until) = read;
        assert_eq!(holds.chat_muted_until_unix_ms, Some(until));
        assert_eq!(holds.jailed_until_unix_ms, None, "a jail that ended");
        assert_eq!(lifted, AccountHolds::default());
        assert!(!unknown);
    }

    #[tokio::test]
    async fn a_report_closes_once_per_world() {
        let (first, again, other_world, reviews) = with_test_schema(async |pool| {
            GLOBAL_MIGRATOR.run(pool).await.expect("migrate");
            let first = close_report(pool, WORLD, REPORT, None, "warned")
                .await
                .expect("close");
            let again = close_report(pool, WORLD, REPORT, None, "muted")
                .await
                .expect("again");
            let other_world = close_report(pool, OTHER_WORLD, REPORT, None, "no case")
                .await
                .expect("other world");
            let reviews = report_reviews(pool, WORLD).await.expect("reviews");
            (first, again, other_world, reviews)
        })
        .await;
        assert!(first && !again && other_world);
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].outcome, "warned", "the first close stays");
    }

    #[tokio::test]
    async fn a_row_is_rolled_back_once_and_a_release_frees_it() {
        let (first, overlap, marked, released) = with_test_schema(async |pool| {
            GLOBAL_MIGRATOR.run(pool).await.expect("migrate");
            let first = claim_rollback(pool, WORLD, CHARACTER, &[1, 2], None)
                .await
                .expect("claim");
            let overlap = claim_rollback(pool, WORLD, CHARACTER, &[2, 3], None)
                .await
                .expect("overlap");
            let marked = rolled_back(pool, WORLD, &[1, 2, 3]).await.expect("marked");
            release_rollback(pool, WORLD, &[1, 2])
                .await
                .expect("release");
            let released = rolled_back(pool, WORLD, &[1, 2, 3]).await.expect("marked");
            (first, overlap, marked, released)
        })
        .await;
        assert_eq!(first, Ok(()));
        assert_eq!(overlap, Err(vec![2]), "row 2 was rolled back before");
        assert_eq!(marked, [1, 2], "a refused claim marks no row");
        assert!(released.is_empty());
    }
}
