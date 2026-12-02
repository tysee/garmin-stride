//! src/scheduler/due.rs holds the pure rules of `workout_due_no_activity`: when a weekday's
//! check runs in the configured zone, which Coach sessions are still due (not done, moved or
//! removed) and whether a stored activity of the same sport family already covers one.

use crate::config::SchedulerSettings;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::Tz;

/// The check instant of a local date: its weekday's configured time in the zone.
pub fn check_at(settings: &SchedulerSettings, zone: Tz, date: NaiveDate) -> Option<DateTime<Utc>> {
    super::local_instant(zone, date, settings.due.at(date.weekday()))
}

/// The family of a Garmin sport or activity type key; `None` for keys too broad to compare.
pub fn sport_family(key: &str) -> Option<&'static str> {
    let key = key.to_ascii_lowercase();
    [
        ("run", "running"),
        ("cycl", "cycling"),
        ("bik", "cycling"),
        ("swim", "swimming"),
        ("strength", "strength"),
        ("walk", "walking"),
        ("hik", "walking"),
        ("row", "rowing"),
        ("yoga", "yoga"),
        ("pilates", "pilates"),
    ]
    .into_iter()
    .find(|(fragment, _)| key.contains(fragment))
    .map(|(_, family)| family)
}

/// What the check needs to know about one scheduled Coach session of the day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueSession {
    pub schedule_id: u64,
    pub workout_id: u64,
    pub sport: String,
    /// Garmin already linked an activity to the session.
    pub linked_activity: bool,
    /// Stride moved it away or removed it, or such a change is still unresolved.
    pub moved_or_removed: bool,
}

/// Whether the session is due with no activity: not linked, not moved or removed, and no
/// activity of its sport family on that local day. A workout whose family is unknown is
/// covered by any activity, so a broad workout type never raises a false alarm.
pub fn due_without_activity(session: &DueSession, activity_sports: &[String]) -> bool {
    if session.linked_activity || session.moved_or_removed {
        return false;
    }
    match sport_family(&session.sport) {
        Some(family) => !activity_sports
            .iter()
            .any(|sport| sport_family(sport) == Some(family)),
        None => activity_sports.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DueSettings, LocalTime};
    use chrono::NaiveTime;

    fn session(sport: &str) -> DueSession {
        DueSession {
            schedule_id: 9,
            workout_id: 7,
            sport: sport.into(),
            linked_activity: false,
            moved_or_removed: false,
        }
    }

    #[test]
    fn a_session_is_due_only_without_a_matching_activity_link_move_or_removal() {
        let strength = session("strength_training");
        assert!(due_without_activity(&strength, &[]));
        assert!(due_without_activity(&strength, &["running".into()]));
        assert!(!due_without_activity(
            &strength,
            &["strength_training".into()]
        ));
        assert!(!due_without_activity(
            &session("running"),
            &["treadmill_running".into()]
        ));
        assert!(!due_without_activity(
            &session("cycling"),
            &["indoor_cycling".into()]
        ));
        for blocked in [
            DueSession {
                linked_activity: true,
                ..strength.clone()
            },
            DueSession {
                moved_or_removed: true,
                ..strength.clone()
            },
        ] {
            assert!(!due_without_activity(&blocked, &[]));
        }
        // A broad workout type is covered by any activity of the day.
        assert!(due_without_activity(&session("other"), &[]));
        assert!(!due_without_activity(
            &session("other"),
            &["walking".into()]
        ));
    }

    #[test]
    fn check_times_follow_weekdays_and_the_zone_across_daylight_saving() {
        let settings = SchedulerSettings::default();
        let riyadh = chrono_tz::Asia::Riyadh;
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d).unwrap_or_default();
        // Wednesday 2 December: 21:00 Riyadh. Friday 4 December: 13:00.
        assert_eq!(
            check_at(&settings, riyadh, day(2)).map(|t| t.to_rfc3339()),
            Some("2026-12-02T18:00:00+00:00".into())
        );
        assert_eq!(
            check_at(&settings, riyadh, day(4)).map(|t| t.to_rfc3339()),
            Some("2026-12-04T10:00:00+00:00".into())
        );
        // An override of one weekday leaves the others at their defaults.
        let custom = SchedulerSettings {
            due: DueSettings {
                wed: LocalTime(NaiveTime::from_hms_opt(19, 30, 0).unwrap_or_default()),
                ..DueSettings::default()
            },
            ..SchedulerSettings::default()
        };
        assert_eq!(
            check_at(&custom, riyadh, day(2)).map(|t| t.to_rfc3339()),
            Some("2026-12-02T16:30:00+00:00".into())
        );
        // New York, Sunday 1 November 2026 (clocks fall back at 02:00): 21:00 EST is 02:00 UTC
        // the next day; on Sunday 25 October, still EDT, it was 01:00 UTC.
        let new_york = chrono_tz::America::New_York;
        let date = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap_or_default();
        assert_eq!(
            check_at(&settings, new_york, date(11, 1)).map(|t| t.to_rfc3339()),
            Some("2026-11-02T02:00:00+00:00".into())
        );
        assert_eq!(
            check_at(&settings, new_york, date(10, 25)).map(|t| t.to_rfc3339()),
            Some("2026-10-26T01:00:00+00:00".into())
        );
    }
}
