//! src/events/detect.rs holds the pure rules that turn a stored snapshot change into events.
//! Callers pass only what the rule needs (signals, identities), never whole records, so a
//! rule cannot leak personal values into a payload.

use super::NewEvent;
use std::collections::BTreeSet;

/// What one stored health day says about waking up and weighing in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DaySignals {
    /// Sleep is available with an end time.
    pub woke_up: bool,
    /// Timestamps of the day's weigh-ins.
    pub weigh_ins: Vec<String>,
}

/// Events for one health day replacing `previous` (None when the day was never stored).
/// Only a recent day is news: its Garmin calendar date is at most one day before the UTC date
/// of `at`, so importing a past range (or a first import) stays quiet.
pub fn health_day_events(
    date: &str,
    at: &str,
    previous: Option<&DaySignals>,
    current: &DaySignals,
) -> Vec<NewEvent> {
    let recent = match (
        date.parse::<chrono::NaiveDate>(),
        at.get(..10).map(str::parse::<chrono::NaiveDate>),
    ) {
        (Ok(day), Some(Ok(today))) => day >= today - chrono::Duration::days(1),
        _ => false,
    };
    let mut events = Vec::new();
    if !recent {
        return events;
    }
    if current.woke_up && !previous.is_some_and(|p| p.woke_up) {
        events.push(NewEvent::sleep_synced(date, at));
    }
    for observed in &current.weigh_ins {
        if !previous.is_some_and(|p| p.weigh_ins.contains(observed)) {
            events.push(NewEvent::weight_recorded(date, observed, at));
        }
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
        };
        let t = "2026-12-02T07:00:00.000Z";
        let kinds = |events: Vec<NewEvent>| events.into_iter().map(|e| e.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(health_day_events("2026-12-02", t, None, &awake)),
            [EventType::SleepSynced, EventType::WeightRecorded]
        );
        assert!(health_day_events("2026-12-02", t, Some(&awake), &awake).is_empty());
        assert!(health_day_events("2026-12-02", t, Some(&asleep), &asleep).is_empty());
        // Yesterday (a local calendar ahead of UTC) still counts; older days are history.
        assert_eq!(health_day_events("2026-12-01", t, None, &awake).len(), 2);
        assert!(health_day_events("2026-11-30", t, None, &awake).is_empty());
        assert!(health_day_events("2026-12-02", "not a time", None, &awake).is_empty());
        let second = DaySignals {
            woke_up: true,
            weigh_ins: vec![
                "2026-12-02T05:00:00.000Z".into(),
                "2026-12-02T18:00:00.000Z".into(),
            ],
        };
        let events = health_day_events("2026-12-02", t, Some(&awake), &second);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].dedupe_key,
            "weight_recorded:2026-12-02:2026-12-02T18:00:00.000Z"
        );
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
