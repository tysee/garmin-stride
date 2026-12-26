//! src/interface/responses.rs maps history domain records into the v1 JSON
//! contract shared by the CLI and MCP tools, including explicit integration status.

use crate::history::{Activity, ActivityDetailsView, HistorySummary, SwimEffort, Swimming};
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct StatusResponse {
    pub version: &'static str,
    pub activity_count: u64,
    pub garmin_integration: &'static str,
    pub history_scope: &'static str,
    pub last_sync_requested_limit: Option<u32>,
    pub last_successful_sync_at: Option<String>,
}

impl From<HistorySummary> for StatusResponse {
    fn from(summary: HistorySummary) -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            activity_count: summary.activity_count,
            garmin_integration: if summary.last_sync.is_some() {
                "previously_synced"
            } else {
                "not_synced"
            },
            history_scope: "local_recent_pages",
            last_sync_requested_limit: summary.last_sync.as_ref().map(|s| s.requested_limit),
            last_successful_sync_at: summary.last_sync.map(|s| s.completed_at),
        }
    }
}

#[derive(Serialize)]
pub(super) struct ActivityResponse {
    garmin_id: String,
    name: String,
    sport: String,
    started_at: String,
    duration_seconds: f64,
    distance_meters: Option<f64>,
}

impl From<Activity> for ActivityResponse {
    fn from(activity: Activity) -> Self {
        Self {
            garmin_id: activity.garmin_id,
            name: activity.name,
            sport: activity.sport,
            started_at: activity.started_at,
            duration_seconds: activity.duration_seconds,
            distance_meters: activity.distance_meters,
        }
    }
}

#[derive(Serialize)]
pub(super) struct ActivityPage {
    activities: Vec<ActivityResponse>,
}

impl From<Vec<Activity>> for ActivityPage {
    fn from(activities: Vec<Activity>) -> Self {
        Self {
            activities: activities.into_iter().map(Into::into).collect(),
        }
    }
}

/// v1 per-activity details: every value is nullable and absent readings are null, never 0.
/// `status` is `available` when Garmin reported at least one value, `no_data` when an import
/// found none and `not_synced` when no import has stored details for this activity yet.
pub(super) fn activity_details(view: ActivityDetailsView) -> serde_json::Value {
    let ActivityDetailsView {
        activity,
        details,
        workout_name,
    } = view;
    let status = match &details {
        None => "not_synced",
        Some(stored) if stored.details.is_empty() => "no_data",
        Some(_) => "available",
    };
    let synced_at = details.as_ref().map(|d| d.synced_at.clone());
    let d = details.map(|d| d.details).unwrap_or_default();
    let [z1, z2, z3, z4, z5] = d.hr_zones_seconds;
    serde_json::json!({
        "activity": ActivityResponse::from(activity),
        "details": {
            "status": status,
            "synced_at": synced_at,
            "heart_rate": {"avg_bpm": d.avg_hr_bpm, "max_bpm": d.max_hr_bpm},
            "hr_zones_seconds": {"z1": z1, "z2": z2, "z3": z3, "z4": z4, "z5": z5},
            "calories_kcal": d.calories_kcal,
            "training_effect": {
                "aerobic": d.aerobic_training_effect,
                "anaerobic": d.anaerobic_training_effect,
                "label": d.training_effect_label,
            },
            "training_load": d.training_load,
            "workout_id": d.workout_id,
            "workout_name": workout_name,
            "swimming": d.swimming.as_ref().map(swimming),
        },
        "scope": "local_snapshot",
    })
}

/// A pool swim: totals, then each interval with its lengths, numbered from 1 in swum order.
fn swimming(swim: &Swimming) -> serde_json::Value {
    let mut value = swim_effort(&swim.total);
    value["pool_length_meters"] = serde_json::json!(swim.pool_length_meters);
    value["intervals"] = swim
        .intervals
        .iter()
        .enumerate()
        .map(|(index, interval)| {
            let mut value = swim_effort(&interval.effort);
            value["index"] = (index + 1).into();
            value["lengths"] = interval
                .lengths
                .iter()
                .enumerate()
                .map(|(index, length)| {
                    let mut value = swim_effort(length);
                    value["index"] = (index + 1).into();
                    value
                })
                .collect();
            value
        })
        .collect();
    value
}
fn swim_effort(effort: &SwimEffort) -> serde_json::Value {
    serde_json::json!({
        "stroke_type": effort.stroke_type,
        "distance_meters": effort.distance_meters,
        "moving_seconds": effort.moving_seconds,
        "rest_seconds": effort.rest_seconds,
        "moving_pace_seconds_per_100m": effort.pace_seconds_per_100m(),
        "strokes": effort.strokes,
        "swolf": effort.swolf,
    })
}

/// One journal event as models, the CLI and webhook receivers see it. The payload is the
/// whitelisted `data` only; delivery fields describe this server's webhook attempts.
pub(super) fn event(event: &crate::events::Event) -> serde_json::Value {
    serde_json::json!({
        "seq": event.seq,
        "event_id": event.event_id,
        "type": event.kind.as_str(),
        "occurred_at": event.occurred_at,
        "date": event.date,
        "data": event.data,
        "delivery": {
            "state": event.state.as_str(),
            "attempts": event.attempts,
            "last_status": event.last_status,
            "next_attempt_at": event.next_attempt_at,
            "delivered_at": event.delivered_at,
        },
    })
}

/// A page of events with the cursor for the next read.
pub(super) fn event_page(events: &[crate::events::Event], limit: usize) -> serde_json::Value {
    serde_json::json!({
        "events": events.iter().map(event).collect::<Vec<_>>(),
        "next_after_seq": events.last().map(|e| e.seq),
        "more": events.len() == limit,
        "retention_days": crate::events::RETENTION_DAYS,
        "scope": "local_journal",
    })
}
