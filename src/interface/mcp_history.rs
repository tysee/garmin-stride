//! src/interface/mcp_history.rs exposes versioned, bounded local activity searches and
//! connection diagnostics so a model can identify its capabilities and inspect older history.

use super::{
    mcp::{HistoryMcp, history_error, join_error, result},
    responses::{ActivityResponse, StatusResponse},
};
use crate::{health::Date, history::ActivityQuery};
use rmcp::{
    ErrorData, RoleServer, handler::server::wrapper::Parameters, model::CallToolResult, schemars,
    service::RequestContext, tool, tool_router,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchInput {
    /// Optional inclusive UTC date, YYYY-MM-DD. This differs from Garmin's local-date sync filter.
    start: Option<String>,
    end: Option<String>,
    /// Exact sport key from stored activities; omitted includes all sports.
    sport: Option<String>,
    /// Literal, ASCII case-insensitive substring of the activity name.
    name: Option<String>,
    limit: usize,
    offset: Option<usize>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct EventsInput {
    /// Return events with a larger sequence number; omitted or 0 starts at the oldest kept.
    after_seq: Option<u64>,
    /// Page size, 1..=100; omitted reads 50.
    limit: Option<usize>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ActivityInput {
    garmin_id: String,
}

#[tool_router(router = history_tools, vis = "pub(super)")]
impl HistoryMcp {
    #[tool(
        description = "Read this connection's toolset version, Garmin grant, server busy state and local activity/health coverage. No network access, credentials or filesystem paths. Use after reconnecting and after a timeout; busy is server-wide, and an idle server does not resolve a pending write.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn get_capabilities_v1(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let profile = self.profile(&context)?;
        let allowed = profile.garmin.is_some();
        let busy = self.network_busy();
        let permit = self.blocking_permit().await?;
        let value = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let history = profile.history.summary().map_err(history_error)?;
            let health = profile.health.summary().map_err(super::mcp::health_error)?;
            let scheduler = profile.scheduler.load().map_err(|error| {
                tracing::error!(
                    operation = "scheduler_state",
                    error_kind = %super::log_fields::error_kind(&error),
                    "scheduler state read failed"
                );
                ErrorData::internal_error("local scheduler state is unavailable", None)
            })?;
            let enabled = profile.background_sync;
            let scheduler = json!({
                "enabled": enabled,
                "mode": scheduler.as_ref().filter(|_| enabled).map_or(if enabled { "waiting" } else { "off" }, |s| s.mode.as_str()),
                "last_tick_at": scheduler.as_ref().and_then(|s| s.last_tick_at.clone()),
                "next_tick_at": scheduler.as_ref().filter(|_| enabled).and_then(|s| s.next_tick_at.clone()),
                "last_error": scheduler.as_ref().and_then(|s| s.last_error.clone()),
            });
            Ok(json!({"contract_version":1,"toolset_version":"2026-12-26-swimming.1","coach_support":{"window_days":7,"relative_load":true,"minimum_repetitions":true,"adaptation":"reviewed_drafts","rescheduling":true,"rescheduling_scope":"single_session","scheduling":true,"scheduling_scope":"single_workout"},"garmin_access":allowed,
                "garmin_operation_running":busy,"history":StatusResponse::from(history),
                "health":{"day_count":health.day_count,"latest":health.latest.map(|d|d.to_string())},
                "watch_receipt_supported":false,"sync_credentials":"profile_private_file",
                "scheduler":scheduler,"events":{"supported":true,"retention_days":crate::events::RETENTION_DAYS}}))
        }).await.map_err(join_error)??;
        result(value)
    }
    #[tool(
        description = "Search stored activities, newest first, by optional inclusive UTC dates, exact sport and literal name substring, with limit and offset. Omitting every filter pages the whole local history. Returns the matching total and next_offset; a full page may be followed by an empty page. No Garmin refresh occurs; use sync_activities_v1 explicitly when needed.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn search_activities_v1(
        &self,
        Parameters(input): Parameters<SearchInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let date = |value: Option<String>| {
            value
                .map(|v| v.parse::<Date>().map(Into::into))
                .transpose()
                .map_err(super::mcp::health_error)
        };
        let query = ActivityQuery {
            start: date(input.start)?,
            end: date(input.end)?,
            sport: input.sport,
            name: input.name,
            limit: input.limit,
            offset: input.offset.unwrap_or(0),
        };
        let history = self.profile(&context)?.history;
        let permit = self.blocking_permit().await?;
        let value = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let page = history.search(&query).map_err(history_error)?;
            let rows = page.activities;
            let next = (rows.len()==query.limit).then_some(query.offset+rows.len());
            Ok(json!({"activities":rows.into_iter().map(ActivityResponse::from).collect::<Vec<_>>(),"total":page.total,"next_offset":next,"scope":"local_snapshot","date_basis":"UTC"}))
        }).await.map_err(join_error)??;
        result(value)
    }
    #[tool(
        description = "Read one saved activity by its exact Garmin ID even when it is outside the recent history page. This is a summary; get_activity_sets_v1 reads strength sets. Missing means not stored locally.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn get_activity_v1(
        &self,
        Parameters(input): Parameters<ActivityInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let history = self.profile(&context)?.history;
        let permit = self.blocking_permit().await?;
        let row = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            history.find(&input.garmin_id)
        })
        .await
        .map_err(join_error)?
        .map_err(history_error)?;
        result(json!({"activity":row.map(ActivityResponse::from),"scope":"local_snapshot"}))
    }
    #[tool(
        description = "Read one saved activity's details by exact Garmin ID: average/max heart rate, seconds in heart-rate zones 1-5, calories, aerobic/anaerobic Training Effect and label, training load, and the linked Garmin workout ID with its full local library name. For a lap_swimming activity, swimming holds pool length, moving time and pace per 100 m without rest at the wall, rest, strokes, average SWOLF, and the same values per interval and per length with the detected stroke; it stays null for other sports and until sync_activity_details_v1 has read the swim. Every value is null when Garmin did not report it (never 0). details.status is available, no_data or not_synced (sync_activities_v1 or sync_activity_details_v1 imports details). Units are in field names. No Garmin access; activity is null when not stored.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn get_activity_details_v1(
        &self,
        Parameters(input): Parameters<ActivityInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let history = self.profile(&context)?.history;
        let permit = self.blocking_permit().await?;
        let view = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            history.details(&input.garmin_id)
        })
        .await
        .map_err(join_error)?
        .map_err(history_error)?;
        result(match view {
            Some(view) => super::responses::activity_details(view),
            None => json!({"activity":null,"details":null,"scope":"local_snapshot"}),
        })
    }
    #[tool(
        description = "Read this profile's event journal in ascending seq order after after_seq: activity_created, sleep_synced, weight_recorded, daily_summary_updated (yesterday's daily totals changed), coach_schedule_changed, workout_due_no_activity and garmin_session_expired. Payloads hold only types, dates and Garmin IDs; read the matching tool for values. Pass next_after_seq to continue; more=false means caught up. Events are kept 30 days. Read-only; delivery shows webhook state, not whether a model has seen the event.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn get_events_v1(
        &self,
        Parameters(input): Parameters<EventsInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let limit = input.limit.unwrap_or(50);
        if !(1..=crate::events::MAX_EVENT_PAGE).contains(&limit) {
            return Err(ErrorData::invalid_params("limit must be 1..=100", None));
        }
        let events = self.profile(&context)?.events;
        let permit = self.blocking_permit().await?;
        let page = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            events.page(input.after_seq.unwrap_or(0), limit, None)
        })
        .await
        .map_err(join_error)?
        .map_err(|error| {
            tracing::error!(
                operation = "event_journal",
                error_kind = %super::log_fields::error_kind(&error),
                "event journal read failed"
            );
            ErrorData::internal_error("local event journal is unavailable", None)
        })?;
        result(super::responses::event_page(&page, limit))
    }
}
