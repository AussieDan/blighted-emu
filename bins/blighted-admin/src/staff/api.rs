// SPDX-License-Identifier: AGPL-3.0-or-later
//! The staff routes: the reports queue, the world audit log, the economy rows of a character,
//! and the staff actions. Each action checks the actor's role on the server ([`ActionRole`]),
//! needs a reason, acts on the character's account, and writes an admin audit row with who,
//! the target and the reason ([`crate::access::Access::record`]).
//!
//! A change of a player in the game goes through the sim that has it: a warning, the holds
//! ([`AdminAction::SetHolds`]), a kick ([`AdminAction::KickAccount`]) and the take of a
//! rollback ([`AdminAction::TakeGoods`]). A rollback of an offline character takes from its
//! saved coins and bag ([`nw_db::take_saved_goods`]); what a rollback gives back is owed as a
//! delivery, which the character's sim gives it ([`nw_db::owe_deliveries`]).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use nw_bus::{AdminAction, StaffHolds};
use nw_common::time::unix_ms;
use nw_db::{AccountHold, AccountHolds, SavedTake, WorldAuditKind, WorldAuditQuery};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::access::session::Actor;
use crate::gm::api::{Gm, gm, kick_account, send_to_every_sim};
use crate::server::AppState;
use crate::staff::{
    ACTION_ROLES, ActionRole, JAIL, KICK, MUTE, PERM_BAN, REPORTS, ROLLBACK, ReportFilter,
    ReportStateFilter, Staff, TEMP_BAN, WARN, WORLD_AUDIT, role_name, rollback_change,
};

/// `GET`: the reports queue.
pub const REPORTS_ROUTE: &str = "/api/staff/reports";
/// `GET`: one report with its proof.
pub const REPORT_ROUTE: &str = "/api/staff/reports/{id}";
/// `POST`: closes one report.
pub const CLOSE_REPORT_ROUTE: &str = "/api/staff/reports/{id}/close";
/// `GET`: the world audit log.
pub const WORLD_AUDIT_ROUTE: &str = "/api/staff/world-audit";
/// `GET`: one world audit row.
pub const WORLD_AUDIT_ROW_ROUTE: &str = "/api/staff/world-audit/{id}";
/// `GET`: the economy rows of a character.
pub const ECONOMY_ROUTE: &str = "/api/staff/economy";
/// `GET`: every staff action with its lowest role.
pub const ROLES_ROUTE: &str = "/api/staff/roles";
/// `POST`: sends a warning to a player.
pub const WARN_ROUTE: &str = "/api/staff/warn";
/// `POST`: mutes an account's chat, or lifts the mute.
pub const MUTE_ROUTE: &str = "/api/staff/mute";
/// `POST`: kicks an account's players.
pub const KICK_ROUTE: &str = "/api/staff/kick";
/// `POST`: jails an account's players, or releases them.
pub const JAIL_ROUTE: &str = "/api/staff/jail";
/// `POST`: bans an account for some hours or for good.
pub const BAN_ROUTE: &str = "/api/staff/ban";
/// `POST`: rolls back economy rows of a character.
pub const ROLLBACK_ROUTE: &str = "/api/staff/rollback";

/// Rows a list gives by default, and at most.
const DEFAULT_ROWS: i64 = 100;
const MAX_ROWS: i64 = 500;
/// Longest reason, report outcome and warning, in characters.
pub const MAX_TEXT_CHARS: usize = 500;
/// Longest chat mute and jail: 30 days.
pub const MAX_HOLD_MINUTES: u32 = 30 * 24 * 60;
/// Longest temporary ban: 365 days.
pub const MAX_BAN_HOURS: u32 = 365 * 24;
/// Most economy rows one rollback takes back.
pub const MAX_ROLLBACK_ROWS: usize = 100;
const MS_PER_MINUTE: u64 = 60_000;
const MS_PER_HOUR: u64 = 3_600_000;
/// The answer of every staff route on a site without `[staff]`.
const NO_STAFF: &str = "the staff pages need [staff] in the configuration";

/// The staff routes.
pub fn staff_routes() -> Router<AppState> {
    Router::new()
        .route(REPORTS_ROUTE, get(reports))
        .route(REPORT_ROUTE, get(report))
        .route(CLOSE_REPORT_ROUTE, post(close_report))
        .route(WORLD_AUDIT_ROUTE, get(world_audit))
        .route(WORLD_AUDIT_ROW_ROUTE, get(world_audit_row))
        .route(ECONOMY_ROUTE, get(economy))
        .route(ROLES_ROUTE, get(roles))
        .route(WARN_ROUTE, post(warn))
        .route(MUTE_ROUTE, post(mute))
        .route(KICK_ROUTE, post(kick))
        .route(JAIL_ROUTE, post(jail))
        .route(BAN_ROUTE, post(ban))
        .route(ROLLBACK_ROUTE, post(rollback))
}

/// The query of the reports queue.
#[derive(Debug, Deserialize)]
struct ReportsParams {
    #[serde(default)]
    state: ReportStateFilter,
    reason: Option<u32>,
    reported: Option<Uuid>,
    before: Option<i64>,
    limit: Option<i64>,
}

/// The kind of world audit rows a list holds.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum KindParam {
    GmCommand,
    Suspect,
    Economy,
}

impl KindParam {
    const fn kind(self) -> WorldAuditKind {
        match self {
            Self::GmCommand => WorldAuditKind::GmCommand,
            Self::Suspect => WorldAuditKind::Suspect,
            Self::Economy => WorldAuditKind::Economy,
        }
    }
}

/// The query of the world audit log.
#[derive(Debug, Deserialize)]
struct WorldAuditParams {
    kind: Option<KindParam>,
    character: Option<Uuid>,
    account: Option<Uuid>,
    before: Option<i64>,
    limit: Option<i64>,
}

/// The query of the economy rows of a character.
#[derive(Debug, Deserialize)]
struct EconomyParams {
    character: Uuid,
    before: Option<i64>,
    limit: Option<i64>,
}

/// A report's close.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloseRequest {
    /// What staff did about it.
    pub outcome: String,
}

/// A warning for the player of a character.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarnRequest {
    /// The character.
    pub character: Uuid,
    /// What the player reads.
    pub text: String,
    /// Why, for the audit log.
    pub reason: String,
}

/// A kick of the account of a character.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KickRequest {
    /// The character.
    pub character: Uuid,
    /// Why, for the audit log.
    pub reason: String,
}

/// A chat mute or a jail of the account of a character.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldRequest {
    /// The character.
    pub character: Uuid,
    /// How long, in minutes; 0 lifts it.
    pub minutes: u32,
    /// Why, for the audit log.
    pub reason: String,
}

/// A ban of the account of a character.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaffBanRequest {
    /// The character.
    pub character: Uuid,
    /// How long, in hours; `None` is for good.
    #[serde(default)]
    pub hours: Option<u32>,
    /// Why, for the audit log.
    pub reason: String,
}

/// A rollback of economy rows of a character.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackRequest {
    /// The character.
    pub character: Uuid,
    /// The economy audit rows to take back.
    pub rows: Vec<i64>,
    /// Why, for the audit log.
    pub reason: String,
}

/// A staff action with its lowest role name, for the page.
#[derive(Debug, Serialize)]
struct RoleView {
    action: &'static str,
    rank: nw_db::AdminRank,
    role: &'static str,
}

/// The 404 of a site without the staff pages.
fn no_staff() -> Response {
    (StatusCode::NOT_FOUND, NO_STAFF).into_response()
}

/// 403 when `actor` is below the role of `role` (a read is not audited).
fn read_refused(actor: &Actor, role: ActionRole) -> Option<Response> {
    (actor.rank < role.rank).then(|| {
        (
            StatusCode::FORBIDDEN,
            format!("this needs the {} role", role_name(role.rank)),
        )
            .into_response()
    })
}

/// The rows a list asks for, from 1 to [`MAX_ROWS`].
fn rows(limit: Option<i64>) -> i64 {
    limit.unwrap_or(DEFAULT_ROWS).clamp(1, MAX_ROWS)
}

/// The answer of a database failure.
fn failed(error: &nw_db::DbError) -> Response {
    tracing::warn!(%error, "staff rows");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("failed: {error}"),
    )
        .into_response()
}

/// Why `text` is no good as a reason, an outcome or a warning.
fn text_problem(what: &str, text: &str) -> Option<String> {
    if text.trim().is_empty() {
        Some(format!("{what} is empty"))
    } else if text.chars().count() > MAX_TEXT_CHARS {
        Some(format!("{what} is longer than {MAX_TEXT_CHARS} characters"))
    } else {
        None
    }
}

async fn reports(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(params): Query<ReportsParams>,
) -> Response {
    if let Some(refused) = read_refused(&actor, REPORTS) {
        return refused;
    }
    let Some(staff) = &state.staff else {
        return no_staff();
    };
    let filter = ReportFilter {
        state: params.state,
        reason: params.reason,
        reported: params.reported,
        before_id: params.before,
        limit: rows(params.limit),
    };
    match staff.reports(&filter).await {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => failed(&error),
    }
}

async fn report(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Response {
    if let Some(refused) = read_refused(&actor, REPORTS) {
        return refused;
    }
    let Some(staff) = &state.staff else {
        return no_staff();
    };
    match staff.report(id).await {
        Ok(Some(view)) => Json(view).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "no such report").into_response(),
        Err(error) => failed(&error),
    }
}

async fn close_report(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    Json(request): Json<CloseRequest>,
) -> Response {
    let gm = gm(
        &state,
        &actor,
        "staff_close_report",
        format!("report {id}"),
        &request,
    );
    if let Some(refused) = gm.refused(REPORTS.rank).await {
        return refused;
    }
    if let Some(problem) = text_problem("the outcome", &request.outcome) {
        return bad_request(&gm, problem).await;
    }
    let Some(staff) = &state.staff else {
        return no_staff();
    };
    let (status, result) = match staff.report(id).await {
        Ok(None) => (StatusCode::NOT_FOUND, "no such report".to_owned()),
        Ok(Some(_)) => match staff
            .close_report(id, actor.account, request.outcome.trim())
            .await
        {
            Ok(true) => (StatusCode::OK, "done".to_owned()),
            Ok(false) => (StatusCode::CONFLICT, "closed before".to_owned()),
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed: {error}"),
            ),
        },
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed: {error}"),
        ),
    };
    gm.audit(&result).await;
    (status, result).into_response()
}

async fn world_audit(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(params): Query<WorldAuditParams>,
) -> Response {
    if let Some(refused) = read_refused(&actor, WORLD_AUDIT) {
        return refused;
    }
    let Some(staff) = &state.staff else {
        return no_staff();
    };
    let query = WorldAuditQuery {
        kind: params.kind.map(KindParam::kind),
        character: params.character,
        account: params.account,
        before_id: params.before,
        limit: rows(params.limit),
    };
    match staff.world_audit(&query).await {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => failed(&error),
    }
}

async fn world_audit_row(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Response {
    if let Some(refused) = read_refused(&actor, WORLD_AUDIT) {
        return refused;
    }
    let Some(staff) = &state.staff else {
        return no_staff();
    };
    match staff.world_audit_row(id).await {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "no such row").into_response(),
        Err(error) => failed(&error),
    }
}

async fn economy(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(params): Query<EconomyParams>,
) -> Response {
    if let Some(refused) = read_refused(&actor, WORLD_AUDIT) {
        return refused;
    }
    let Some(staff) = &state.staff else {
        return no_staff();
    };
    match staff
        .economy(params.character, params.before, rows(params.limit))
        .await
    {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => failed(&error),
    }
}

async fn roles() -> Response {
    Json(
        ACTION_ROLES
            .iter()
            .map(|role| RoleView {
                action: role.action,
                rank: role.rank,
                role: role_name(role.rank),
            })
            .collect::<Vec<_>>(),
    )
    .into_response()
}

/// 400 with `problem`, and its audit row.
async fn bad_request(gm: &Gm<'_>, problem: String) -> Response {
    gm.audit(&format!("refused: {problem}")).await;
    (StatusCode::BAD_REQUEST, problem).into_response()
}

/// The checks every action on a character makes: the role, the reason, the staff pages and
/// the character's account. The staff pages and the account, or the answer (with its audit
/// row).
async fn target<'a>(
    gm: &Gm<'_>,
    state: &'a AppState,
    role: ActionRole,
    character: Uuid,
    reason: &str,
) -> Result<(&'a Staff, Uuid), Response> {
    if let Some(refused) = gm.refused(role.rank).await {
        return Err(refused);
    }
    if let Some(problem) = text_problem("the reason", reason) {
        return Err(bad_request(gm, problem).await);
    }
    let Some(staff) = &state.staff else {
        return Err(no_staff());
    };
    match staff.account_of(character).await {
        Ok(Some(account)) => Ok((staff, account)),
        Ok(None) => {
            let result = "the world has no such character".to_owned();
            gm.audit(&result).await;
            Err((StatusCode::NOT_FOUND, result).into_response())
        }
        Err(error) => {
            let result = format!("failed: {error}");
            gm.audit(&result).await;
            Err((StatusCode::INTERNAL_SERVER_ERROR, result).into_response())
        }
    }
}

/// The audit target of a character.
fn character_target(character: Uuid) -> String {
    format!("character {character}")
}

async fn warn(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(request): Json<WarnRequest>,
) -> Response {
    let gm = gm(
        &state,
        &actor,
        WARN.action,
        character_target(request.character),
        &request,
    );
    if let Err(response) = target(&gm, &state, WARN, request.character, &request.reason).await {
        return response;
    }
    if let Some(problem) = text_problem("the warning", &request.text) {
        return bad_request(&gm, problem).await;
    }
    let action = AdminAction::WarnCharacter {
        character: request.character,
        text: request.text.trim().to_owned(),
    };
    let (status, result) = match send_to_every_sim(&state, &gm, &action).await {
        None => (
            StatusCode::BAD_GATEWAY,
            "no live link to the sims".to_owned(),
        ),
        Some(spread) if !spread.done.is_empty() => (
            StatusCode::OK,
            format!("done on {}", spread.done.join(", ")),
        ),
        Some(spread) if !spread.failed.is_empty() => (
            StatusCode::BAD_GATEWAY,
            format!("not confirmed on {}", spread.failed.join(", ")),
        ),
        Some(_) => (
            StatusCode::NOT_FOUND,
            "the player is not in the game".to_owned(),
        ),
    };
    gm.audit(&result).await;
    (status, result).into_response()
}

async fn kick(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(request): Json<KickRequest>,
) -> Response {
    let gm = gm(
        &state,
        &actor,
        KICK.action,
        character_target(request.character),
        &request,
    );
    let account = match target(&gm, &state, KICK, request.character, &request.reason).await {
        Ok((_, account)) => account,
        Err(response) => return response,
    };
    let (status, result) = kick_account(&state, &gm, account).await;
    gm.audit(&result).await;
    (status, result).into_response()
}

/// The end of a hold or a ban of `amount` units of `unit_ms` from now; `None` for 0.
fn end_after(amount: u32, unit_ms: u64) -> Option<u64> {
    (amount > 0).then(|| unix_ms().saturating_add(u64::from(amount).saturating_mul(unit_ms)))
}

/// Sets `hold` on the account of the request for its minutes (0 lifts it) and gives the
/// account's players in the game their new holds.
async fn hold(state: AppState, actor: Actor, request: HoldRequest, role: ActionRole) -> Response {
    let gm = gm(
        &state,
        &actor,
        role.action,
        character_target(request.character),
        &request,
    );
    let (staff, account) = match target(&gm, &state, role, request.character, &request.reason).await
    {
        Ok(found) => found,
        Err(response) => return response,
    };
    if request.minutes > MAX_HOLD_MINUTES {
        return bad_request(
            &gm,
            format!("minutes must be 0 (lift) to {MAX_HOLD_MINUTES}"),
        )
        .await;
    }
    let kind = if role == MUTE {
        AccountHold::ChatMute
    } else {
        AccountHold::Jail
    };
    let holds = match staff
        .set_hold(account, kind, end_after(request.minutes, MS_PER_MINUTE))
        .await
    {
        Ok(Some(holds)) => holds,
        Ok(None) => {
            let result = "the global database has no such account".to_owned();
            gm.audit(&result).await;
            return (StatusCode::NOT_FOUND, result).into_response();
        }
        Err(error) => {
            let result = format!("failed: {error}");
            gm.audit(&result).await;
            return (StatusCode::INTERNAL_SERVER_ERROR, result).into_response();
        }
    };
    let action = AdminAction::SetHolds {
        account,
        holds: staff_holds(holds),
    };
    let (status, result) = match send_to_every_sim(&state, &gm, &action).await {
        None => (
            StatusCode::BAD_GATEWAY,
            "stored; no live link to the sims: it holds from the next join".to_owned(),
        ),
        Some(spread) if !spread.failed.is_empty() => (
            StatusCode::BAD_GATEWAY,
            format!("stored; not confirmed on {}", spread.failed.join(", ")),
        ),
        Some(spread) if spread.done.is_empty() => (
            StatusCode::OK,
            "done; not in the game: it holds from the next join".to_owned(),
        ),
        Some(spread) => (
            StatusCode::OK,
            format!("done on {}", spread.done.join(", ")),
        ),
    };
    gm.audit(&result).await;
    (status, result).into_response()
}

/// The holds of the global database as the sims take them.
fn staff_holds(holds: AccountHolds) -> StaffHolds {
    StaffHolds {
        chat_muted_until_ms: holds.chat_muted_until_unix_ms,
        jailed_until_ms: holds.jailed_until_unix_ms,
    }
}

async fn mute(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(request): Json<HoldRequest>,
) -> Response {
    hold(state, actor, request, MUTE).await
}

async fn jail(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(request): Json<HoldRequest>,
) -> Response {
    hold(state, actor, request, JAIL).await
}

async fn ban(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(request): Json<StaffBanRequest>,
) -> Response {
    let role = if request.hours.is_some() {
        TEMP_BAN
    } else {
        PERM_BAN
    };
    let gm = gm(
        &state,
        &actor,
        role.action,
        character_target(request.character),
        &request,
    );
    let (staff, account) = match target(&gm, &state, role, request.character, &request.reason).await
    {
        Ok(found) => found,
        Err(response) => return response,
    };
    let until = match request.hours {
        Some(hours) if (1..=MAX_BAN_HOURS).contains(&hours) => end_after(hours, MS_PER_HOUR),
        Some(_) => {
            return bad_request(&gm, format!("hours must be 1 to {MAX_BAN_HOURS}")).await;
        }
        None => None,
    };
    let (status, result) = match staff.ban(account, until).await {
        Ok(true) => kick_account(&state, &gm, account).await,
        Ok(false) => (
            StatusCode::NOT_FOUND,
            "the global database has no such account".to_owned(),
        ),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed: {error}"),
        ),
    };
    gm.audit(&result).await;
    (status, result).into_response()
}

async fn rollback(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(request): Json<RollbackRequest>,
) -> Response {
    let gm = gm(
        &state,
        &actor,
        ROLLBACK.action,
        character_target(request.character),
        &request,
    );
    let (staff, _) = match target(&gm, &state, ROLLBACK, request.character, &request.reason).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let mut ids = request.rows.clone();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() || ids.len() > MAX_ROLLBACK_ROWS {
        return bad_request(&gm, format!("pick 1 to {MAX_ROLLBACK_ROWS} rows")).await;
    }
    let (status, result) =
        roll_back(&state, &gm, staff, request.character, &ids, actor.account).await;
    gm.audit(&result).await;
    (status, result).into_response()
}

/// Rolls back the economy rows `ids` of `character` for `by`: marks them, takes what the
/// character got (through its sim when it is in the game, from its saved goods when not), then
/// owes it what it lost. A failed take unmarks the rows.
async fn roll_back(
    state: &AppState,
    gm: &Gm<'_>,
    staff: &Staff,
    character: Uuid,
    ids: &[i64],
    by: Option<Uuid>,
) -> (StatusCode, String) {
    let rows = match staff.economy_by_id(ids).await {
        Ok(rows) => rows,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed: {error}"),
            );
        }
    };
    if rows.len() != ids.len() {
        return (
            StatusCode::NOT_FOUND,
            "a row is not in the economy audit".to_owned(),
        );
    }
    let change = match rollback_change(&rows, character) {
        Ok(change) if change.is_empty() => {
            return (
                StatusCode::BAD_REQUEST,
                "the rows change nothing".to_owned(),
            );
        }
        Ok(change) => change,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()),
    };
    match staff.claim_rollback(character, ids, by).await {
        Ok(Ok(())) => {}
        Ok(Err(before)) => {
            return (
                StatusCode::CONFLICT,
                format!("rolled back before: rows {before:?}"),
            );
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed: {error}"),
            );
        }
    }
    let taken = take(state, gm, staff, character, &change).await;
    let (status, mut result) = match taken {
        Ok(taken) => (StatusCode::OK, taken),
        Err((status, refusal)) => {
            let released = staff.release_rollback(ids).await;
            let note = released.err().map_or_else(String::new, |error| {
                format!("; the rows stay marked: {error}")
            });
            return (status, format!("{refusal}{note}"));
        }
    };
    if let Err(error) = staff.give_back(character, &change).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{result}; the give-back failed: {error}"),
        );
    }
    if change.give_coins > 0 || !change.give_items.is_empty() {
        result
            .push_str("; the give-back is owed: the sim gives it while the player is in the game");
    }
    (status, result)
}

/// Takes the take part of `change` from `character`: through its sim when it is in the game,
/// from its saved goods when no sim has it. The text of what happened, or the answer of a
/// refusal.
async fn take(
    state: &AppState,
    gm: &Gm<'_>,
    staff: &Staff,
    character: Uuid,
    change: &crate::staff::GoodsChange,
) -> Result<String, (StatusCode, String)> {
    if change.take_coins == 0 && change.take_items.is_empty() {
        return Ok("done; nothing to take".to_owned());
    }
    let action = AdminAction::TakeGoods {
        character,
        coins: change.take_coins,
        items: change.take_items.clone(),
    };
    let Some(spread) = send_to_every_sim(state, gm, &action).await else {
        return Err((
            StatusCode::BAD_GATEWAY,
            "no live link to the sims: whether the player is in the game is not known".to_owned(),
        ));
    };
    // One sim at most has the character: its answer counts over the silence of another.
    if !spread.done.is_empty() {
        return Ok(format!("done; taken on {}", spread.done.join(", ")));
    }
    if !spread.failed.is_empty() {
        return Err((
            StatusCode::CONFLICT,
            format!("not taken: {}", spread.failed.join(", ")),
        ));
    }
    match staff
        .take_saved(character, change.take_coins, &change.take_items)
        .await
    {
        Ok(SavedTake::Taken) => Ok("done; taken from the saved character".to_owned()),
        Ok(SavedTake::NoSuchCharacter) => Err((
            StatusCode::NOT_FOUND,
            "the world has no such character".to_owned(),
        )),
        Ok(SavedTake::TooFewCoins { held }) => Err((
            StatusCode::CONFLICT,
            format!("not taken: the character holds {held} coin hundredths"),
        )),
        Ok(SavedTake::TooFewItems { item, held }) => Err((
            StatusCode::CONFLICT,
            format!("not taken: the bag holds {held} of {item}"),
        )),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed: {error}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use http_body_util::BodyExt;
    use nw_bus::AdminReply;
    use nw_db::{EconomyRow, PlayerReportRow, WorldAuditRow};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::access::store::memory::lock as lock_store;
    use crate::gm::api::tests::{Fixture, LISTEN, answer_next, fixture, post, results, sent};
    use crate::guard::{ADMIN_HEADER, ADMIN_HEADER_VALUE};
    use crate::server::router;
    use crate::staff::memory::{AccountState, MemoryStaff, SavedGoods, lock};
    use crate::staff::{GAME_MASTER, MODERATOR, StaffStore};

    const CHARACTER: Uuid = Uuid::from_u128(0x100);
    const ACCOUNT: Uuid = Uuid::from_u128(0x200);
    const OTHER: Uuid = Uuid::from_u128(0x101);
    const REASON: &str = "spam in global chat";
    const ORE: &str = "OreT1";
    /// Coins of the offline character, hundredths.
    const SAVED_COINS: u64 = 5_000;
    /// The economy rows of the tests: a delivery of the character (300 coins and 5 ore got),
    /// and a trade where the other character gave it 2 ore.
    const DELIVERY_ROW: i64 = 1;
    const TRADE_ROW: i64 = 2;
    const OTHERS_ROW: i64 = 3;

    struct Staffed {
        fixture: Fixture,
        staff: Arc<Mutex<MemoryStaff>>,
    }

    fn report(id: i64, reason: i64) -> PlayerReportRow {
        PlayerReportRow {
            id,
            at_unix_ms: 0,
            reporter: OTHER,
            reported: CHARACTER,
            reported_name: "Quickfoot".to_owned(),
            reason,
            category: 0,
            comment: "too fast".to_owned(),
            detail: String::new(),
            locale: "en-us".to_owned(),
            proof: json!({ "moves": [[1.0, 2.0]] }),
        }
    }

    fn economy_row(
        id: i64,
        character: Uuid,
        other: Option<Uuid>,
        coins: i64,
        quantity: i32,
    ) -> EconomyRow {
        EconomyRow {
            id,
            at_unix_ms: 0,
            kind: if other.is_some() {
                nw_db::ECONOMY_KIND_PLAYER_TRADE.to_owned()
            } else {
                "trading_post_delivered".to_owned()
            },
            character,
            other,
            contract: None,
            coins,
            item: Some(ORE.to_owned()),
            quantity,
            rolls: nw_db::SavedItemRolls::default(),
        }
    }

    fn staffed() -> Staffed {
        let mut memory = MemoryStaff {
            reports: vec![report(1, 1), report(2, 2), report(3, 2)],
            world_audit: vec![WorldAuditRow {
                id: 1,
                at_unix_ms: 0,
                kind: WorldAuditKind::Suspect.name().to_owned(),
                sim: "sim-a".to_owned(),
                account: Some(ACCOUNT),
                character: Some(CHARACTER),
                command: "move".to_owned(),
                target: "too_fast".to_owned(),
                detail: json!({ "score": 30 }),
                result: "flagged".to_owned(),
            }],
            economy: vec![
                economy_row(DELIVERY_ROW, CHARACTER, None, 300, 5),
                economy_row(TRADE_ROW, OTHER, Some(CHARACTER), 0, -2),
                economy_row(OTHERS_ROW, OTHER, None, -50, 0),
            ],
            ..MemoryStaff::default()
        };
        memory.characters.insert(CHARACTER, ACCOUNT);
        memory.accounts.insert(ACCOUNT, AccountState::default());
        memory.saved.insert(
            CHARACTER,
            SavedGoods {
                coins: SAVED_COINS,
                items: [(ORE.to_owned(), 7)].into(),
            },
        );
        let staff = Arc::new(Mutex::new(memory));
        let mut fixture = fixture();
        fixture.state = fixture
            .state
            .clone()
            .with_staff(Staff::new(Uuid::nil(), StaffStore::Memory(staff.clone())));
        Staffed { fixture, staff }
    }

    fn get(uri: &str) -> Request<Body> {
        Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header(header::HOST, LISTEN)
            .header(ADMIN_HEADER, ADMIN_HEADER_VALUE)
            .body(Body::empty())
            .expect("request")
    }

    /// The answer of the whole site (local mode: an admin) to `request`.
    async fn send(staffed: &Staffed, request: Request<Body>) -> (StatusCode, String) {
        let response = router(staffed.fixture.state.clone())
            .oneshot(request)
            .await
            .expect("response");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, String::from_utf8(body.to_vec()).expect("text"))
    }

    /// The answer of the staff routes to `request` of an actor of `rank`.
    async fn send_as(
        staffed: &Staffed,
        rank: nw_db::AdminRank,
        request: Request<Body>,
    ) -> StatusCode {
        let actor = Actor {
            account: Some(Uuid::from_u128(0x900)),
            username: "staffer".to_owned(),
            rank,
        };
        staff_routes()
            .layer(Extension(actor))
            .with_state(staffed.fixture.state.clone())
            .oneshot(request)
            .await
            .expect("response")
            .status()
    }

    fn json_of(text: &str) -> Value {
        serde_json::from_str(text).expect("json")
    }

    #[tokio::test]
    async fn the_queue_lists_filters_shows_proof_and_closes_a_report_once() {
        let staffed = staffed();
        let (status, open) = send(&staffed, get(REPORTS_ROUTE)).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<i64> = json_of(&open)
            .as_array()
            .expect("rows")
            .iter()
            .map(|view| view["report"]["id"].as_i64().expect("id"))
            .collect();
        assert_eq!(ids, [3, 2, 1], "newest first");
        let (_, by_reason) =
            send(&staffed, get(&format!("{REPORTS_ROUTE}?reason=2&before=3"))).await;
        assert_eq!(json_of(&by_reason).as_array().expect("rows").len(), 1);
        let (status, one) = send(&staffed, get("/api/staff/reports/1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_of(&one)["report"]["proof"]["moves"][0][1], 2.0);
        let close = json!({ "outcome": "warned" });
        let (status, _) = send(&staffed, post("/api/staff/reports/1/close", &close)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send(&staffed, post("/api/staff/reports/1/close", &close)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, open) = send(&staffed, get(REPORTS_ROUTE)).await;
        assert_eq!(
            json_of(&open).as_array().expect("rows").len(),
            2,
            "a closed report leaves the queue"
        );
        let (_, closed) = send(&staffed, get(&format!("{REPORTS_ROUTE}?state=closed"))).await;
        assert_eq!(json_of(&closed)[0]["review"]["outcome"], "warned");
        assert_eq!(results(&staffed.fixture), ["done", "closed before"]);
        let (status, _) = send(&staffed, get("/api/staff/reports/99")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_moderator_reads_reports_but_not_the_world_audit_or_the_economy() {
        let staffed = staffed();
        assert_eq!(
            send_as(&staffed, MODERATOR, get(REPORTS_ROUTE)).await,
            StatusCode::OK
        );
        for uri in [
            WORLD_AUDIT_ROUTE.to_owned(),
            format!("{ECONOMY_ROUTE}?character={CHARACTER}"),
        ] {
            assert_eq!(
                send_as(&staffed, MODERATOR, get(&uri)).await,
                StatusCode::FORBIDDEN,
                "{uri}"
            );
            assert_eq!(
                send_as(&staffed, GAME_MASTER, get(&uri)).await,
                StatusCode::OK,
                "{uri}"
            );
        }
        let (_, rows) = send(
            &staffed,
            get(&format!(
                "{WORLD_AUDIT_ROUTE}?kind=suspect&character={CHARACTER}"
            )),
        )
        .await;
        assert_eq!(json_of(&rows)[0]["detail"]["score"], 30);
        let (_, none) = send(
            &staffed,
            get(&format!("{WORLD_AUDIT_ROUTE}?kind=gm_command")),
        )
        .await;
        assert!(json_of(&none).as_array().expect("rows").is_empty());
        let (status, _) = send(&staffed, get("/api/staff/world-audit/1")).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn the_roles_list_names_every_action_with_its_role() {
        let staffed = staffed();
        let (_, roles) = send(&staffed, get(ROLES_ROUTE)).await;
        let roles = json_of(&roles);
        assert_eq!(roles.as_array().expect("rows").len(), ACTION_ROLES.len());
        let rollback = roles
            .as_array()
            .expect("rows")
            .iter()
            .find(|row| row["action"] == "staff_rollback")
            .expect("rollback");
        assert_eq!(
            (rollback["rank"].clone(), rollback["role"].clone()),
            (json!("head_admin"), json!("admin"))
        );
    }

    #[tokio::test]
    async fn a_warning_needs_a_reason_and_reaches_the_sims_with_an_audit_row() {
        let staffed = staffed();
        let no_reason = json!({ "character": CHARACTER, "text": "stop", "reason": " " });
        let (status, _) = send(&staffed, post(WARN_ROUTE, &no_reason)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            sent(&staffed.fixture).is_empty(),
            "nothing sent without a reason"
        );
        answer_next(&staffed.fixture, Some(AdminReply::Done));
        let warn = json!({ "character": CHARACTER, "text": "stop", "reason": REASON });
        let (status, _) = send(&staffed, post(WARN_ROUTE, &warn)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            sent(&staffed.fixture),
            [AdminAction::WarnCharacter {
                character: CHARACTER,
                text: "stop".to_owned()
            }]
        );
        answer_next(&staffed.fixture, Some(AdminReply::NotMine));
        let (status, _) = send(&staffed, post(WARN_ROUTE, &warn)).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the player is not in the game"
        );
        let unknown = json!({ "character": OTHER, "text": "stop", "reason": REASON });
        let (status, _) = send(&staffed, post(WARN_ROUTE, &unknown)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let audit = lock_store(&staffed.fixture.store).audit.clone();
        assert_eq!(audit.len(), 4, "every try has its row");
        assert_eq!(audit[1].command, WARN.action);
        assert_eq!(audit[1].target, format!("character {CHARACTER}"));
        assert_eq!(audit[1].detail["reason"], REASON, "the row keeps why");
        assert!(audit[0].result.starts_with("refused: the reason"));
    }

    #[tokio::test]
    async fn a_mute_is_stored_sent_to_the_sims_and_0_minutes_lifts_it() {
        let staffed = staffed();
        answer_next(&staffed.fixture, Some(AdminReply::Done));
        let before = unix_ms();
        let mute = json!({ "character": CHARACTER, "minutes": 10, "reason": REASON });
        let (status, _) = send(&staffed, post(MUTE_ROUTE, &mute)).await;
        assert_eq!(status, StatusCode::OK);
        let until = lock(&staffed.staff).accounts[&ACCOUNT]
            .holds
            .chat_muted_until_unix_ms
            .expect("muted");
        assert!(until >= before + 10 * MS_PER_MINUTE);
        assert_eq!(
            sent(&staffed.fixture),
            [AdminAction::SetHolds {
                account: ACCOUNT,
                holds: StaffHolds {
                    chat_muted_until_ms: Some(until),
                    jailed_until_ms: None
                }
            }]
        );
        answer_next(&staffed.fixture, Some(AdminReply::NotMine));
        let lift = json!({ "character": CHARACTER, "minutes": 0, "reason": REASON });
        let (status, body) = send(&staffed, post(MUTE_ROUTE, &lift)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("next join"), "{body}");
        assert_eq!(
            lock(&staffed.staff).accounts[&ACCOUNT].holds,
            AccountHolds::default()
        );
        let too_long =
            json!({ "character": CHARACTER, "minutes": MAX_HOLD_MINUTES + 1, "reason": REASON });
        let (status, _) = send(&staffed, post(MUTE_ROUTE, &too_long)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_jail_needs_a_game_master_and_keeps_the_mute() {
        let staffed = staffed();
        let jail = json!({ "character": CHARACTER, "minutes": 30, "reason": REASON });
        assert_eq!(
            send_as(&staffed, MODERATOR, post(JAIL_ROUTE, &jail)).await,
            StatusCode::FORBIDDEN
        );
        lock(&staffed.staff)
            .accounts
            .get_mut(&ACCOUNT)
            .expect("account")
            .holds
            .chat_muted_until_unix_ms = Some(u64::MAX);
        answer_next(&staffed.fixture, Some(AdminReply::Done));
        assert_eq!(
            send_as(&staffed, GAME_MASTER, post(JAIL_ROUTE, &jail)).await,
            StatusCode::OK
        );
        assert!(matches!(
            &sent(&staffed.fixture)[..],
            [AdminAction::SetHolds {
                holds: StaffHolds {
                    chat_muted_until_ms: Some(u64::MAX),
                    jailed_until_ms: Some(_)
                },
                ..
            }]
        ));
        assert_eq!(
            results(&staffed.fixture),
            ["refused: rank", "done on sim-a"]
        );
    }

    #[tokio::test]
    async fn a_temporary_and_a_permanent_ban_are_stored_and_kick_the_account() {
        let staffed = staffed();
        answer_next(&staffed.fixture, Some(AdminReply::Done));
        let temporary = json!({ "character": CHARACTER, "hours": 24, "reason": REASON });
        let (status, _) = send(&staffed, post(BAN_ROUTE, &temporary)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            lock(&staffed.staff).accounts[&ACCOUNT]
                .banned_until
                .is_some()
        );
        assert!(!lock(&staffed.staff).accounts[&ACCOUNT].banned);
        answer_next(&staffed.fixture, Some(AdminReply::Done));
        let permanent = json!({ "character": CHARACTER, "reason": REASON });
        let (status, _) = send(&staffed, post(BAN_ROUTE, &permanent)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(lock(&staffed.staff).accounts[&ACCOUNT].banned);
        assert_eq!(
            sent(&staffed.fixture),
            vec![AdminAction::KickAccount { account: ACCOUNT }; 2]
        );
        let commands: Vec<String> = lock_store(&staffed.fixture.store)
            .audit
            .iter()
            .map(|entry| entry.command.clone())
            .collect();
        assert_eq!(commands, [TEMP_BAN.action, PERM_BAN.action]);
        let zero = json!({ "character": CHARACTER, "hours": 0, "reason": REASON });
        let (status, _) = send(&staffed, post(BAN_ROUTE, &zero)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_kick_reaches_every_sim_for_the_account() {
        let staffed = staffed();
        answer_next(&staffed.fixture, Some(AdminReply::Done));
        let kick = json!({ "character": CHARACTER, "reason": REASON });
        assert_eq!(
            send_as(&staffed, MODERATOR, post(KICK_ROUTE, &kick)).await,
            StatusCode::OK
        );
        assert_eq!(
            sent(&staffed.fixture),
            [AdminAction::KickAccount { account: ACCOUNT }]
        );
    }

    #[tokio::test]
    async fn a_rollback_of_an_online_character_goes_through_its_sim_once() {
        let staffed = staffed();
        let rollback =
            json!({ "character": CHARACTER, "rows": [DELIVERY_ROW, TRADE_ROW], "reason": "dupe" });
        assert_eq!(
            send_as(&staffed, GAME_MASTER, post(ROLLBACK_ROUTE, &rollback)).await,
            StatusCode::FORBIDDEN
        );
        answer_next(&staffed.fixture, Some(AdminReply::Done));
        let (status, body) = send(&staffed, post(ROLLBACK_ROUTE, &rollback)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            sent(&staffed.fixture),
            [AdminAction::TakeGoods {
                character: CHARACTER,
                coins: 300,
                items: vec![(ORE.to_owned(), 7)],
            }],
            "the delivery's 300 coins and 5 ore, and the 2 ore of the trade"
        );
        assert_eq!(
            lock(&staffed.staff).saved[&CHARACTER].coins,
            SAVED_COINS,
            "the sim took it"
        );
        let (status, _) = send(&staffed, post(ROLLBACK_ROUTE, &rollback)).await;
        assert_eq!(status, StatusCode::CONFLICT, "a row is rolled back once");
        let (_, rows) = send(
            &staffed,
            get(&format!("{ECONOMY_ROUTE}?character={CHARACTER}")),
        )
        .await;
        let rolled: Vec<bool> = json_of(&rows)
            .as_array()
            .expect("rows")
            .iter()
            .map(|view| view["rolled_back"].as_bool().expect("flag"))
            .collect();
        assert_eq!(rolled, [true, true]);
    }

    #[tokio::test]
    async fn a_rollback_of_an_offline_character_takes_from_its_saved_goods_or_nothing() {
        let staffed = staffed();
        lock(&staffed.staff)
            .saved
            .get_mut(&CHARACTER)
            .expect("saved")
            .coins = 100;
        answer_next(&staffed.fixture, Some(AdminReply::NotMine));
        let rollback = json!({ "character": CHARACTER, "rows": [DELIVERY_ROW], "reason": "dupe" });
        let (status, body) = send(&staffed, post(ROLLBACK_ROUTE, &rollback)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(
            lock(&staffed.staff).rolled_back.is_empty(),
            "a refused take marks no row"
        );
        lock(&staffed.staff)
            .saved
            .get_mut(&CHARACTER)
            .expect("saved")
            .coins = SAVED_COINS;
        answer_next(&staffed.fixture, Some(AdminReply::NotMine));
        let (status, body) = send(&staffed, post(ROLLBACK_ROUTE, &rollback)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let memory = lock(&staffed.staff);
        assert_eq!(memory.saved[&CHARACTER].coins, SAVED_COINS - 300);
        assert_eq!(memory.saved[&CHARACTER].items[ORE], 2);
        assert!(memory.rolled_back.contains(&DELIVERY_ROW));
    }

    #[tokio::test]
    async fn a_rollback_gives_back_what_the_character_lost_and_refuses_rows_of_others() {
        let staffed = staffed();
        lock(&staffed.staff)
            .economy
            .push(economy_row(4, CHARACTER, Some(OTHER), -700, -1));
        let give_back = json!({ "character": CHARACTER, "rows": [4], "reason": "scammed" });
        let (status, body) = send(&staffed, post(ROLLBACK_ROUTE, &give_back)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(sent(&staffed.fixture).is_empty(), "nothing to take");
        let owed: Vec<(u64, Option<(String, u32)>)> = lock(&staffed.staff)
            .owed
            .iter()
            .map(|delivery| (delivery.coins, delivery.item.clone()))
            .collect();
        assert_eq!(owed, [(700, None), (0, Some((ORE.to_owned(), 1)))]);
        let others = json!({ "character": CHARACTER, "rows": [OTHERS_ROW], "reason": "dupe" });
        let (status, _) = send(&staffed, post(ROLLBACK_ROUTE, &others)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let missing = json!({ "character": CHARACTER, "rows": [99], "reason": "dupe" });
        let (status, _) = send(&staffed, post(ROLLBACK_ROUTE, &missing)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_site_without_staff_pages_answers_404() {
        let plain = fixture();
        let response = router(plain.state.clone())
            .oneshot(get(REPORTS_ROUTE))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
