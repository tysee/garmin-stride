//! src/events/detect.rs holds the pure rules that turn a stored snapshot change into events.
//! Callers pass only what the rule needs (signals, identities), never whole records, so a
//! rule cannot leak personal values into a payload.

use super::NewEvent;
use std::collections::BTreeSet;

/// What one stored health day says about waking up, weighing in and its daily totals.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DaySignals {
    /// Sleep is available with an end time.
    pub woke_up: bool,
    /// Timestamps of the day's weigh-ins.
    pub weigh_ins: Vec<String>,
    /// A digest of the daily summary's values, to compare two snapshots without the values;
    /// `None` when the day holds no daily summary.
    pub daily: Option<[u8; 32]>,
}

/// Events for one health day replacing `previous` (None when the day was never stored).
/// Only a recent day is news: its Garmin calendar date is at most one day before the UTC date
/// of `at`, so importing a past range (or a first import) stays quiet. `today` is the Garmin
/// calendar date of `at` in the configured zone: a changed daily summary is news only for the
/// day before it, which has ended, and only against a stored one.
pub fn health_day_events(
    date: &str,
    at: &str,
    today: chrono::NaiveDate,
    previous: Option<&DaySignals>,
    current: &DaySignals,
) -> Vec<NewEvent> {
    let mut events = Vec::new();
    let Ok(day) = date.parse::<chrono::NaiveDate>() else {
        return events;
    };
    let recent = at
        .get(..10)
        .and_then(|utc| utc.parse::<chrono::NaiveDate>().ok())
        .is_some_and(|utc| day >= utc - chrono::Duration::days(1));
    if recent {
        if current.woke_up && !previous.is_some_and(|p| p.woke_up) {
            events.push(NewEvent::sleep_synced(date, at));
        }
        for observed in &current.weigh_ins {
            if !previous.is_some_and(|p| p.weigh_ins.contains(observed)) {
                events.push(NewEvent::weight_recorded(date, observed, at));
            }
        }
    }
    if day.succ_opt() == Some(today)
        && current.daily.is_some()
        && previous.is_some_and(|p| p.daily.is_some() && p.daily != current.daily)
    {
        events.push(NewEvent::daily_summary_updated(date, at));
    }
    events
}

/// One Coach calendar entry: schedule ID, Garmin calendar date and workout ID.
pub type CoachEntry = (u64, String, u64);

/// An event when a re-imported Coach window differs from its previous import; the first
/// import of a window is a baseline, not a change.
pub fn coach_schedule_changed(
    window_start: &str,
    window_end: &str,
    previous: Option<&BTreeSet<CoachEntry>>,
    current: &BTreeSet<CoachEntry>,
    at: &str,
) -> Option<NewEvent> {
    let previous = previous?;
    if previous == current {
        return None;
    }
    let canonical = current
        .iter()
        .map(|(schedule, date, workout)| format!("{schedule}|{date}|{workout}"))
        .collect::<Vec<_>>()
        .join(";");
    let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
    let fact: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(NewEvent::coach_schedule_changed(
        window_start,
        window_end,
        "garmin",
        &fact,
        at,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventType;

    #[test]
    fn health_events_fire_on_transitions_only() {
        let asleep = DaySignals::default();
        let awake = DaySignals {
            woke_up: true,
            weigh_ins: vec!["2026-12-02T05:00:00.000Z".into()],
            daily: None,
        };
        let t = "2026-12-02T07:00:00.000Z";
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 2).unwrap_or_default();
        let kinds = |events: Vec<NewEvent>| events.into_iter().map(|e| e.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(health_day_events("2026-12-02", t, today, None, &awake)),
            [EventType::SleepSynced, EventType::WeightRecorded]
        );
        assert!(health_day_events("2026-12-02", t, today, Some(&awake), &awake).is_empty());
        assert!(health_day_events("2026-12-02", t, today, Some(&asleep), &asleep).is_empty());
        // Yesterday (a local calendar ahead of UTC) still counts; older days are history.
        assert_eq!(
            health_day_events("2026-12-01", t, today, None, &awake).len(),
            2
        );
        assert!(health_day_events("2026-11-30", t, today, None, &awake).is_empty());
        assert!(health_day_events("2026-12-02", "not a time", today, None, &awake).is_empty());
        let second = DaySignals {
            woke_up: true,
            weigh_ins: vec![
                "2026-12-02T05:00:00.000Z".into(),
                "2026-12-02T18:00:00.000Z".into(),
            ],
            daily: None,
        };
        let events = health_day_events("2026-12-02", t, today, Some(&awake), &second);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].dedupe_key,
            "weight_recorded:2026-12-02:2026-12-02T18:00:00.000Z"
        );
    }

    #[test]
    fn a_changed_daily_summary_is_news_for_yesterday_only_and_against_a_stored_one() {
        let at = "2026-12-03T22:30:00.000Z";
        // Local 01:30 on 4 December (UTC+3): the UTC date is still the 3rd.
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap_or_default();
        let early = DaySignals {
            daily: Some([1; 32]),
            ..DaySignals::default()
        };
        let finished = DaySignals {
            daily: Some([2; 32]),
            ..DaySignals::default()
        };
        let events = health_day_events("2026-12-03", at, today, Some(&early), &finished);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventType::DailySummaryUpdated);
        assert_eq!(
            events[0].dedupe_key,
            format!("daily_summary_updated:2026-12-03:{at}")
        );
        assert_eq!(events[0].data.date.as_deref(), Some("2026-12-03"));
        // West of UTC the UTC date can be a day ahead: local 18:00 on 4 December at UTC-8.
        let west = "2026-12-05T02:00:00.000Z";
        let events = health_day_events("2026-12-03", west, today, Some(&early), &finished);
        assert_eq!(events.len(), 1);
        // Unchanged totals, a first import, today's running totals or a missing summary: quiet.
        for (date, previous, current) in [
            ("2026-12-03", Some(&finished), &finished),
            ("2026-12-03", None, &finished),
            ("2026-12-04", Some(&early), &finished),
            ("2026-12-03", Some(&DaySignals::default()), &finished),
            ("2026-12-03", Some(&early), &DaySignals::default()),
        ] {
            let kinds: Vec<_> = health_day_events(date, at, today, previous, current)
                .into_iter()
                .map(|e| e.kind)
                .collect();
            assert!(!kinds.contains(&EventType::DailySummaryUpdated), "{date}");
        }
    }

    #[test]
    fn coach_change_needs_a_baseline_and_a_difference() {
        let one: BTreeSet<CoachEntry> = [(1, "2026-12-02".into(), 7)].into();
        let moved: BTreeSet<CoachEntry> = [(1, "2026-12-03".into(), 7)].into();
        assert!(coach_schedule_changed("a", "b", None, &one, "t").is_none());
        assert!(coach_schedule_changed("a", "b", Some(&one), &one, "t").is_none());
        let event = coach_schedule_changed("a", "b", Some(&one), &moved, "t");
        let again = coach_schedule_changed("a", "b", Some(&one), &moved, "t");
        assert!(event.is_some());
        assert_eq!(event.map(|e| e.dedupe_key), again.map(|e| e.dedupe_key));
    }
}
