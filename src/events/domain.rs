//! src/events/domain.rs defines event types and their whitelisted payload. A payload carries
//! only types, dates and Garmin identifiers: never activity or workout names, weight, heart
//! rate or sleep values. Constructors build each type's dedupe key so one fact is one event.

use serde::{Deserialize, Serialize};

/// Events older than this are pruned; one fact never repeats inside the window.
pub const RETENTION_DAYS: i64 = 30;
/// Largest page of events one read returns.
pub const MAX_EVENT_PAGE: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventType {
    ActivityCreated,
    SleepSynced,
    WeightRecorded,
    DailySummaryUpdated,
    CoachScheduleChanged,
    WorkoutDueNoActivity,
    GarminSessionExpired,
}
impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActivityCreated => "activity_created",
            Self::SleepSynced => "sleep_synced",
            Self::WeightRecorded => "weight_recorded",
            Self::DailySummaryUpdated => "daily_summary_updated",
            Self::CoachScheduleChanged => "coach_schedule_changed",
            Self::WorkoutDueNoActivity => "workout_due_no_activity",
            Self::GarminSessionExpired => "garmin_session_expired",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::ActivityCreated,
            Self::SleepSynced,
            Self::WeightRecorded,
            Self::DailySummaryUpdated,
            Self::CoachScheduleChanged,
            Self::WorkoutDueNoActivity,
            Self::GarminSessionExpired,
        ]
        .into_iter()
        .find(|t| t.as_str() == value)
    }
}

/// Delivery state; only `pending` is still sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventState {
    Pending,
    Delivered,
    Dead,
    Expired,
}
impl EventState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Dead => "dead",
            Self::Expired => "expired",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "delivered" => Some(Self::Delivered),
            "dead" => Some(Self::Dead),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

/// Which Garmin credential stopped working.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CredentialKind {
    ConnectSession,
    PersonalKey,
}
impl CredentialKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConnectSession => "connect_session",
            Self::PersonalKey => "personal_key",
        }
    }
}

/// The complete whitelist of payload fields; anything else fails to (de)serialize.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub garmin_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workout_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// An event ready to be recorded; `dedupe_key` identifies the fact.
#[derive(Clone, Debug, PartialEq)]
pub struct NewEvent {
    pub kind: EventType,
    pub dedupe_key: String,
    pub occurred_at: String,
    pub date: Option<String>,
    pub data: EventData,
}
impl NewEvent {
    /// A newly stored activity; `date` is its UTC start date.
    pub fn activity_created(garmin_id: &str, sport: &str, date: &str, at: &str) -> Self {
        Self {
            kind: EventType::ActivityCreated,
            dedupe_key: format!("activity_created:{garmin_id}"),
            occurred_at: at.into(),
            date: Some(date.into()),
            data: EventData {
                garmin_id: Some(garmin_id.into()),
                sport: Some(sport.into()),
                ..EventData::default()
            },
        }
    }
    /// The day's sleep became available with an end time: the user woke up.
    pub fn sleep_synced(date: &str, at: &str) -> Self {
        Self {
            kind: EventType::SleepSynced,
            dedupe_key: format!("sleep_synced:{date}"),
            occurred_at: at.into(),
            date: Some(date.into()),
            data: EventData {
                date: Some(date.into()),
                ..EventData::default()
            },
        }
    }
    /// A weigh-in with a timestamp the previous snapshot of the day did not have.
    pub fn weight_recorded(date: &str, observed_at: &str, at: &str) -> Self {
        Self {
            kind: EventType::WeightRecorded,
            dedupe_key: format!("weight_recorded:{date}:{observed_at}"),
            occurred_at: at.into(),
            date: Some(date.into()),
            data: EventData {
                date: Some(date.into()),
                observed_at: Some(observed_at.into()),
                ..EventData::default()
            },
        }
    }
    /// Yesterday's stored daily summary (steps, calories, intensity minutes, stress and the
    /// other daily totals) changed when it was read again; `at` tells one change from another.
    pub fn daily_summary_updated(date: &str, at: &str) -> Self {
        Self {
            kind: EventType::DailySummaryUpdated,
            dedupe_key: format!("daily_summary_updated:{date}:{at}"),
            occurred_at: at.into(),
            date: Some(date.into()),
            data: EventData {
                date: Some(date.into()),
                ..EventData::default()
            },
        }
    }
    /// The Coach schedule of a window changed. `fact` distinguishes one change from another:
    /// a digest of the new schedule (Garmin) or the journal row that applied it (Stride).
    pub fn coach_schedule_changed(
        window_start: &str,
        window_end: &str,
        origin: &str,
        fact: &str,
        at: &str,
    ) -> Self {
        Self {
            kind: EventType::CoachScheduleChanged,
            dedupe_key: format!("coach_schedule_changed:{window_start}:{fact}"),
            occurred_at: at.into(),
            date: Some(window_start.into()),
            data: EventData {
                window_start: Some(window_start.into()),
                window_end: Some(window_end.into()),
                origin: Some(origin.into()),
                ..EventData::default()
            },
        }
    }
    /// A Coach session is due today and no activity for it exists at the check time.
    pub fn workout_due_no_activity(
        schedule_id: u64,
        date: &str,
        workout_id: u64,
        at: &str,
    ) -> Self {
        Self {
            kind: EventType::WorkoutDueNoActivity,
            dedupe_key: format!("workout_due_no_activity:{schedule_id}:{date}"),
            occurred_at: at.into(),
            date: Some(date.into()),
            data: EventData {
                schedule_id: Some(schedule_id),
                date: Some(date.into()),
                workout_id: Some(workout_id),
                ..EventData::default()
            },
        }
    }
    /// A Garmin credential stopped working; `episode` counts expiries of that credential.
    pub fn garmin_session_expired(kind: CredentialKind, episode: u64, at: &str) -> Self {
        Self {
            kind: EventType::GarminSessionExpired,
            dedupe_key: format!("garmin_session_expired:{}:{episode}", kind.as_str()),
            occurred_at: at.into(),
            date: None,
            data: EventData {
                kind: Some(kind.as_str().into()),
                ..EventData::default()
            },
        }
    }
}

/// A recorded event with its delivery state.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub event_id: String,
    pub kind: EventType,
    pub occurred_at: String,
    pub date: Option<String>,
    pub data: EventData,
    pub state: EventState,
    pub attempts: u32,
    pub next_attempt_at: Option<String>,
    pub last_status: Option<u16>,
    pub delivered_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_whitelist_rejects_personal_fields() {
        for field in [
            "name",
            "activity_name",
            "weight",
            "heart_rate",
            "sleep_seconds",
            "value",
        ] {
            let text = format!(r#"{{"date":"2026-12-02","{field}":1}}"#);
            assert!(
                serde_json::from_str::<EventData>(&text).is_err(),
                "{field} must not be accepted"
            );
        }
        let allowed = [
            NewEvent::activity_created("1", "running", "2026-12-02", "t"),
            NewEvent::sleep_synced("2026-12-02", "t"),
            NewEvent::weight_recorded("2026-12-02", "2026-12-02T05:00:00.000Z", "t"),
            NewEvent::daily_summary_updated("2026-12-02", "t"),
            NewEvent::coach_schedule_changed("2026-11-30", "2026-12-06", "garmin", "ab", "t"),
            NewEvent::workout_due_no_activity(9, "2026-12-02", 7, "t"),
            NewEvent::garmin_session_expired(CredentialKind::ConnectSession, 1, "t"),
        ];
        let keys = [
            "date",
            "garmin_id",
            "kind",
            "observed_at",
            "origin",
            "schedule_id",
            "sport",
            "window_end",
            "window_start",
            "workout_id",
        ];
        for event in allowed {
            let value = serde_json::to_value(&event.data).unwrap_or_default();
            for key in value.as_object().into_iter().flatten().map(|(k, _)| k) {
                assert!(keys.contains(&key.as_str()), "{key}");
            }
            assert!(event.dedupe_key.starts_with(event.kind.as_str()));
        }
    }
}
