//! src/scheduler/policy.rs is the pure background-sync policy: given the current instant, a
//! profile's state and the configuration, it decides what one tick imports (today's health,
//! and once a day the final read of yesterday's) and when the next tick runs. It reads no
//! clock and no storage, so every rule is a table test. Local times are resolved in the
//! configured IANA zone, so windows follow daylight-saving changes.

use crate::config::SchedulerSettings;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;

/// What the policy knows about one profile at a tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileState {
    /// `sleep_synced` was recorded for the local date of `now`: the user woke up.
    pub slept_today: bool,
    /// Yesterday's final health read is done: it ran with today's sleep synced, so after the
    /// watch's morning upload (`settled_on` is yesterday's local date).
    pub yesterday_settled: bool,
    /// Yesterday was read once without a sleep record, when the morning windows closed
    /// (`fallback_read_on`); a sleep synced later still earns the final read.
    pub yesterday_fallback_read: bool,
    /// Consecutive ticks that failed; 0 after a successful one.
    pub failures: u32,
    pub last_coach_at: Option<DateTime<Utc>>,
    /// Stride changed the Coach calendar after the last Coach import.
    pub coach_changed: bool,
    /// The Connect session expired and its file has not changed since.
    pub connect_paused: bool,
    /// The Personal API key was refused and the key file has not changed since.
    pub personal_paused: bool,
    /// Instants of `workout_due_no_activity` checks not yet made.
    pub due_checks: Vec<DateTime<Utc>>,
}

/// Why the next tick is spaced as it is; shown in `get_capabilities_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Inside a morning window before waking up.
    Window,
    Day,
    Night,
    /// Night with background sync paused until the night ends.
    NightOff,
    /// Spacing grows after failed ticks.
    Backoff,
    /// Both Garmin credentials stopped working; only local checks run.
    Paused,
}
impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Day => "day",
            Self::Night => "night",
            Self::NightOff => "night_off",
            Self::Backoff => "backoff",
            Self::Paused => "paused_credentials",
        }
    }
}

/// How one tick reads a local day's health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthPlan {
    Skip,
    /// The whole day, every dataset (Personal API and Connect).
    Day,
    /// The daily summary and weigh-ins only, two requests through the Personal API.
    Summary,
}

/// When yesterday's final read may run within a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settle {
    /// Not in this tick: done already, the morning is still open, or no credential works.
    Skip,
    /// Only once this tick's import of today has found the night's sleep.
    AfterSleep,
    Now,
}

/// The imports of one tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub activities: bool,
    pub strength: bool,
    pub health: HealthPlan,
    /// Yesterday's final read, at most once a day after the watch's morning sync.
    pub yesterday: HealthPlan,
    pub settle: Settle,
    pub coach: bool,
    /// A `workout_due_no_activity` check time has come.
    pub due_check: bool,
}
impl Plan {
    pub fn is_empty(&self) -> bool {
        !self.activities
            && !self.strength
            && self.health == HealthPlan::Skip
            && self.settle == Settle::Skip
            && !self.coach
    }
}

/// The local wall-clock time `time` on `date`, as an instant. A time skipped by a
/// daylight-saving jump resolves to the first valid instant after it.
pub fn local_instant(zone: Tz, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    let naive = date.and_time(time);
    zone.from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            (1..=4)
                .map(|quarter| naive + Duration::minutes(15 * quarter))
                .find_map(|later| zone.from_local_datetime(&later).earliest())
        })
        .map(|at| at.with_timezone(&Utc))
}

/// The Garmin calendar date of an instant in the configured zone.
pub fn local_date(zone: Tz, at: DateTime<Utc>) -> NaiveDate {
    at.with_timezone(&zone).date_naive()
}

fn in_night(settings: &SchedulerSettings, time: NaiveTime) -> bool {
    let (from, to) = (settings.night_from.0, settings.night_to.0);
    if from < to {
        from <= time && time < to
    } else {
        time >= from || time < to
    }
}

/// Whether the morning windows of `now`'s local day are over: yesterday is read for the last
/// time then even without a sleep record (a night without the watch). No windows: at once.
pub fn morning_over(now: DateTime<Utc>, settings: &SchedulerSettings, zone: Tz) -> bool {
    let time = now.with_timezone(&zone).time();
    settings
        .windows
        .iter()
        .map(|w| w.to.0)
        .max()
        .is_none_or(|end| time >= end)
}

/// The configured extra tick a tick due at `due` stands for, if any (for the log).
pub fn extra_tick(due: DateTime<Utc>, settings: &SchedulerSettings, zone: Tz) -> Option<NaiveTime> {
    let date = local_date(zone, due);
    settings
        .extra_ticks
        .iter()
        .map(|t| t.0)
        .find(|time| local_instant(zone, date, *time) == Some(due))
}

/// The imports a tick at `now` performs.
pub fn plan(
    now: DateTime<Utc>,
    state: &ProfileState,
    settings: &SchedulerSettings,
    zone: Tz,
) -> Plan {
    let due_check = state.due_checks.iter().any(|at| *at <= now);
    let personal = !state.personal_paused;
    let connect = !state.connect_paused;
    let coach_due = state.coach_changed
        || due_check
        || state.last_coach_at.is_none_or(|last| {
            now - last >= Duration::minutes(i64::from(settings.coach_interval_minutes))
        });
    // Readiness is read through Connect, so a day import needs both credentials; the summary
    // refresh needs only the Personal API key.
    let full = if personal && connect {
        HealthPlan::Day
    } else if personal {
        HealthPlan::Summary
    } else {
        HealthPlan::Skip
    };
    let health = match full {
        HealthPlan::Day if !state.slept_today => HealthPlan::Day,
        // Without Connect, the day is read in full only once both credentials work again.
        HealthPlan::Day | HealthPlan::Summary if state.slept_today => HealthPlan::Summary,
        _ => HealthPlan::Skip,
    };
    // Yesterday's last read waits for the watch's morning sync, which today's sleep proves.
    // Without a sleep by the windows' end (no watch at night, or a late wake-up) it is read
    // once anyway, and once more if the sleep arrives later.
    let settle = if state.yesterday_settled || full == HealthPlan::Skip {
        Settle::Skip
    } else if state.slept_today
        || (!state.yesterday_fallback_read && morning_over(now, settings, zone))
    {
        Settle::Now
    } else if health == HealthPlan::Day {
        Settle::AfterSleep
    } else {
        Settle::Skip
    };
    Plan {
        activities: personal,
        strength: personal && connect,
        health,
        yesterday: if settle == Settle::Skip {
            HealthPlan::Skip
        } else {
            full
        },
        settle,
        coach: connect && coach_due,
        due_check,
    }
}

/// When the next tick runs after a tick (or a skipped turn) at `now`. `jitter` is a random
/// value in -1.0..=1.0 that spreads the interval by up to `jitter_percent`.
pub fn next_run(
    now: DateTime<Utc>,
    state: &ProfileState,
    settings: &SchedulerSettings,
    zone: Tz,
    jitter: f64,
) -> (DateTime<Utc>, Mode) {
    let local = now.with_timezone(&zone);
    let time = local.time();
    let today = local.date_naive();
    let window = settings
        .windows
        .iter()
        .find(|w| w.from.0 <= time && time < w.to.0);
    let (mut minutes, mut mode) = match window {
        Some(w) if !state.slept_today => (w.interval_minutes, Mode::Window),
        _ if in_night(settings, time) => match settings.night_interval_minutes {
            0 => (settings.day_interval_minutes, Mode::NightOff),
            night => (night, Mode::Night),
        },
        _ => (settings.day_interval_minutes, Mode::Day),
    };
    if state.failures > 0 && mode != Mode::NightOff {
        let ceiling = settings.day_interval_minutes.max(minutes);
        let doubled = u64::from(minutes) << state.failures.min(16);
        minutes = u32::try_from(doubled.min(u64::from(ceiling))).unwrap_or(ceiling);
        mode = Mode::Backoff;
    }
    if state.connect_paused && state.personal_paused && mode != Mode::NightOff {
        mode = Mode::Paused;
    }
    let floor = i64::from(settings.min_interval_minutes) * 60;
    let base = i64::from(minutes) * 60;
    let spread = base as f64 * f64::from(settings.jitter_percent) / 100.0 * jitter.clamp(-1.0, 1.0);
    let seconds = (base + spread.round() as i64).max(floor);
    let mut next = now + Duration::seconds(seconds);
    // Night off: the first tick after the night is its end; a morning window that opens
    // before the night ends keeps its own ticks.
    if settings.night_interval_minutes == 0 && mode != Mode::Window {
        let at = |date: NaiveDate| local_instant(zone, date, settings.night_to.0);
        let probe = next.with_timezone(&zone);
        if in_night(settings, probe.time()) {
            let end_date = if probe.time() < settings.night_to.0 {
                probe.date_naive()
            } else {
                probe.date_naive() + Duration::days(1)
            };
            if let Some(end) = at(end_date) {
                next = end;
            }
        }
    }
    // Never sleep through the start of a morning window that still matters.
    for date in [today, today + Duration::days(1)] {
        if date == today && state.slept_today {
            continue;
        }
        for w in &settings.windows {
            if let Some(start) = local_instant(zone, date, w.from.0)
                && start > now
                && start < next
            {
                next = start;
                if mode == Mode::NightOff {
                    mode = Mode::Window;
                }
            }
        }
    }
    // Extra ticks run at their own local times, whatever the mode.
    for date in [today, today + Duration::days(1)] {
        for time in &settings.extra_ticks {
            if let Some(at) = local_instant(zone, date, time.0)
                && at > now
                && at < next
            {
                next = at;
            }
        }
    }
    // A due check runs at its own time.
    if let Some(check) = state
        .due_checks
        .iter()
        .copied()
        .filter(|at| *at > now)
        .min()
        && check < next
    {
        next = check;
    }
    (next, mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LocalTime, WindowSettings};

    fn settings() -> SchedulerSettings {
        SchedulerSettings {
            jitter_percent: 0,
            ..SchedulerSettings::default()
        }
    }
    fn riyadh() -> Tz {
        chrono_tz::Asia::Riyadh
    }
    /// A Riyadh wall-clock time on 2 December 2026 (UTC+3 all year).
    fn at(hm: &str) -> DateTime<Utc> {
        let time = NaiveTime::parse_from_str(hm, "%H:%M").unwrap_or_default();
        let date = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap_or_default();
        local_instant(riyadh(), date, time).unwrap_or_default()
    }
    fn minutes(from: DateTime<Utc>, to: DateTime<Utc>) -> i64 {
        (to - from).num_minutes()
    }

    #[test]
    fn intervals_follow_window_wake_up_day_night_backoff_and_floor() {
        let s = settings();
        let awake = ProfileState {
            slept_today: true,
            ..ProfileState::default()
        };
        let failing = |failures| ProfileState {
            failures,
            ..ProfileState::default()
        };
        let cases: [(&str, ProfileState, SchedulerSettings, i64, Mode); 9] = [
            // Morning window before waking up: the window's 15 minutes.
            (
                "06:00",
                ProfileState::default(),
                s.clone(),
                15,
                Mode::Window,
            ),
            // After sleep_synced the window falls back to the day interval.
            ("06:00", awake.clone(), s.clone(), 60, Mode::Day),
            ("14:00", ProfileState::default(), s.clone(), 60, Mode::Day),
            // A day tick close to a window start waits only until the window opens.
            ("05:00", ProfileState::default(), s.clone(), 30, Mode::Day),
            // Backoff doubles per failure and stops at the day interval.
            ("06:00", failing(1), s.clone(), 30, Mode::Backoff),
            ("06:00", failing(5), s.clone(), 60, Mode::Backoff),
            // Night off: the night ends at 05:00, before the 05:30 window opens.
            (
                "23:30",
                ProfileState::default(),
                s.clone(),
                330,
                Mode::NightOff,
            ),
            (
                "23:30",
                ProfileState::default(),
                SchedulerSettings {
                    night_interval_minutes: 120,
                    ..s.clone()
                },
                120,
                Mode::Night,
            ),
            // The floor wins over a shorter window interval.
            (
                "06:00",
                ProfileState::default(),
                SchedulerSettings {
                    min_interval_minutes: 20,
                    windows: vec![WindowSettings {
                        from: LocalTime(NaiveTime::from_hms_opt(5, 30, 0).unwrap_or_default()),
                        to: LocalTime(NaiveTime::from_hms_opt(10, 30, 0).unwrap_or_default()),
                        interval_minutes: 20,
                    }],
                    jitter_percent: 50,
                    ..s.clone()
                },
                20,
                Mode::Window,
            ),
        ];
        for (time, state, settings, expected, mode) in cases {
            let jitter = if settings.jitter_percent > 0 {
                -1.0
            } else {
                0.0
            };
            let (next, got) = next_run(at(time), &state, &settings, riyadh(), jitter);
            assert_eq!(
                (minutes(at(time), next), got),
                (expected, mode),
                "{time} {state:?}"
            );
        }
    }

    #[test]
    fn extra_ticks_run_at_their_local_times_even_at_night_and_in_backoff() {
        let hm = |h, m| LocalTime(NaiveTime::from_hms_opt(h, m, 0).unwrap_or_default());
        let s = SchedulerSettings {
            extra_ticks: vec![hm(21, 30), hm(2, 0)],
            ..settings()
        };
        let awake = ProfileState {
            slept_today: true,
            ..ProfileState::default()
        };
        // A day tick at 21:00 waits only until the evening tick.
        let (next, mode) = next_run(at("21:00"), &awake, &s, riyadh(), 0.0);
        assert_eq!((next, mode), (at("21:30"), Mode::Day));
        // With the night off, a 02:00 tick still runs; the next morning's ticks follow it.
        let (night, mode) = next_run(at("22:30"), &awake, &s, riyadh(), 0.0);
        let two = at("02:00") + Duration::days(1);
        assert_eq!((night, mode), (two, Mode::Day));
        let (after, mode) = next_run(two, &ProfileState::default(), &s, riyadh(), 0.0);
        assert_eq!(
            (after, mode),
            (at("05:00") + Duration::days(1), Mode::NightOff)
        );
        // Backoff never waits past an extra tick either.
        let failing = ProfileState {
            failures: 3,
            slept_today: true,
            ..ProfileState::default()
        };
        assert_eq!(
            next_run(at("21:20"), &failing, &s, riyadh(), 0.0).0,
            at("21:30")
        );
        // The log names the extra tick a due time stands for.
        assert_eq!(extra_tick(at("21:30"), &s, riyadh()), Some(hm(21, 30).0));
        assert_eq!(extra_tick(at("21:31"), &s, riyadh()), None);
    }

    #[test]
    fn a_morning_window_that_opens_during_the_night_keeps_its_ticks() {
        let s = SchedulerSettings {
            night_to: LocalTime(NaiveTime::from_hms_opt(7, 0, 0).unwrap_or_default()),
            ..settings()
        };
        // 05:30 is inside the night (until 07:00), yet the window ticks every 15 minutes
        // instead of jumping to the night's end.
        let (next, mode) = next_run(at("05:30"), &ProfileState::default(), &s, riyadh(), 0.0);
        assert_eq!((next, mode), (at("05:45"), Mode::Window));
        // Before the window, the night still sleeps until the window opens.
        let (start, _) = next_run(at("01:00"), &ProfileState::default(), &s, riyadh(), 0.0);
        assert_eq!(start, at("05:30"));
        // After waking, the rest of the night is off again.
        let awake = ProfileState {
            slept_today: true,
            ..ProfileState::default()
        };
        assert_eq!(
            next_run(at("05:30"), &awake, &s, riyadh(), 0.0).0,
            at("07:00")
        );
    }

    #[test]
    fn jitter_spreads_within_its_percentage_and_never_below_the_floor() {
        let s = SchedulerSettings {
            jitter_percent: 10,
            ..settings()
        };
        let now = at("14:00");
        let early = next_run(now, &ProfileState::default(), &s, riyadh(), -1.0).0;
        let late = next_run(now, &ProfileState::default(), &s, riyadh(), 1.0).0;
        assert_eq!((minutes(now, early), minutes(now, late)), (54, 66));
    }

    #[test]
    fn plan_reads_health_until_waking_then_weight_and_coach_on_its_cadence() {
        let s = settings();
        let now = at("06:00");
        let first = plan(now, &ProfileState::default(), &s, riyadh());
        assert_eq!(
            first,
            Plan {
                activities: true,
                strength: true,
                health: HealthPlan::Day,
                yesterday: HealthPlan::Day,
                settle: Settle::AfterSleep,
                coach: true,
                due_check: false
            }
        );
        let recent = ProfileState {
            slept_today: true,
            last_coach_at: Some(now - Duration::minutes(30)),
            ..ProfileState::default()
        };
        let later = plan(now, &recent, &s, riyadh());
        assert_eq!((later.health, later.coach), (HealthPlan::Summary, false));
        // Stride's own calendar write and a due check both refresh Coach early.
        for state in [
            ProfileState {
                coach_changed: true,
                ..recent.clone()
            },
            ProfileState {
                due_checks: vec![now],
                ..recent.clone()
            },
        ] {
            assert!(plan(now, &state, &s, riyadh()).coach);
        }
        // An expired Connect session leaves only Personal API reads.
        let connect_paused = plan(
            now,
            &ProfileState {
                connect_paused: true,
                ..ProfileState::default()
            },
            &s,
            riyadh(),
        );
        assert_eq!(
            (
                connect_paused.activities,
                connect_paused.strength,
                connect_paused.health,
                connect_paused.coach
            ),
            (true, false, HealthPlan::Skip, false)
        );
        let both = ProfileState {
            connect_paused: true,
            personal_paused: true,
            ..ProfileState::default()
        };
        assert!(plan(now, &both, &s, riyadh()).is_empty());
        assert_eq!(next_run(now, &both, &s, riyadh(), 0.0).1, Mode::Paused);
    }

    #[test]
    fn a_due_check_shortens_the_wait_to_its_own_time() {
        let s = settings();
        let state = ProfileState {
            slept_today: true,
            due_checks: vec![at("21:00")],
            ..ProfileState::default()
        };
        let (next, _) = next_run(at("20:30"), &state, &s, riyadh(), 0.0);
        assert_eq!(next, at("21:00"));
        assert!(plan(at("21:00"), &state, &s, riyadh()).due_check);
        assert!(!plan(at("20:59"), &state, &s, riyadh()).due_check);
    }

    #[test]
    fn windows_follow_daylight_saving_time_in_the_configured_zone() {
        let berlin = chrono_tz::Europe::Berlin;
        let s = settings();
        // 29 March 2026: Berlin moves from UTC+1 to UTC+2 at 02:00 local time.
        let night = DateTime::parse_from_rfc3339("2026-03-29T00:30:00Z")
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or_default();
        let (next, mode) = next_run(night, &ProfileState::default(), &s, berlin, 0.0);
        // Night ends at 05:00 CEST = 03:00 UTC, not 04:00 (CET) nor 02:00 (a fixed UTC+3).
        assert_eq!(next.to_rfc3339(), "2026-03-29T03:00:00+00:00");
        assert_eq!(mode, Mode::NightOff);
        let before = DateTime::parse_from_rfc3339("2026-03-29T03:10:00Z")
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or_default();
        let (start, _) = next_run(before, &ProfileState::default(), &s, berlin, 0.0);
        // The 05:30 window opens at 03:30 UTC that day; the day before it was 04:30 UTC.
        assert_eq!(start.to_rfc3339(), "2026-03-29T03:30:00+00:00");
        let day_before = DateTime::parse_from_rfc3339("2026-03-28T04:10:00Z")
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or_default();
        let (start, _) = next_run(day_before, &ProfileState::default(), &s, berlin, 0.0);
        assert_eq!(start.to_rfc3339(), "2026-03-28T04:30:00+00:00");
        // A wall-clock time inside the skipped hour resolves to the first valid instant.
        let skipped = local_instant(
            berlin,
            NaiveDate::from_ymd_opt(2026, 3, 29).unwrap_or_default(),
            NaiveTime::from_hms_opt(2, 30, 0).unwrap_or_default(),
        );
        assert_eq!(
            skipped.map(|t| t.to_rfc3339()),
            Some("2026-03-29T01:00:00+00:00".into())
        );
    }

    /// Garmin requests per import, as the adapters issue them (token exchanges included).
    const ACTIVITIES: u32 = 2;
    const HEALTH_DAY: u32 = 9;
    /// A second day read over the same connection, without another token exchange.
    const ANOTHER_DAY: u32 = 8;
    const SUMMARY: u32 = 3;
    const COACH: u32 = 4;
    /// The morning budget: 05:30 to 10:30 at 15 minutes, waking up at 07:40.
    const MORNING_BUDGET: u32 = 160;

    #[test]
    fn a_morning_stays_within_its_request_budget() {
        let s = settings();
        let mut now = at("05:30");
        let mut state = ProfileState::default();
        let (mut ticks, mut requests) = (0, 0);
        while now < at("10:30") {
            let planned = plan(now, &state, &s, riyadh());
            // The day import at the first tick after waking records sleep_synced.
            let wakes = planned.health == HealthPlan::Day && now >= at("07:40");
            let settles =
                planned.settle == Settle::Now || (planned.settle == Settle::AfterSleep && wakes);
            requests += u32::from(planned.activities) * ACTIVITIES
                + match planned.health {
                    HealthPlan::Day => HEALTH_DAY,
                    HealthPlan::Summary => SUMMARY,
                    HealthPlan::Skip => 0,
                }
                + u32::from(settles) * ANOTHER_DAY
                + u32::from(planned.coach) * COACH;
            if planned.coach {
                state.last_coach_at = Some(now);
            }
            state.slept_today |= wakes;
            state.yesterday_settled |= settles;
            ticks += 1;
            now = next_run(now, &state, &s, riyadh(), 0.0).0;
        }
        // Ten 15-minute ticks up to the one that sees the sleep, then hourly; yesterday is
        // read again once, in the tick that sees the sleep.
        assert_eq!(ticks, 12);
        assert!(state.yesterday_settled);
        assert!(requests <= MORNING_BUDGET, "{requests}");
        assert_eq!(
            requests,
            10 * (ACTIVITIES + HEALTH_DAY) + ANOTHER_DAY + 2 * (ACTIVITIES + SUMMARY) + 3 * COACH
        );
    }

    #[test]
    fn yesterday_is_read_once_after_the_sleep_or_once_the_morning_is_over() {
        let s = settings();
        // Before waking, inside the window: only if this tick's day import finds the sleep.
        let asleep = plan(at("06:00"), &ProfileState::default(), &s, riyadh());
        assert_eq!(
            (asleep.settle, asleep.yesterday),
            (Settle::AfterSleep, HealthPlan::Day)
        );
        // Awake: now, with today's summary.
        let awake = ProfileState {
            slept_today: true,
            ..ProfileState::default()
        };
        let woke = plan(at("08:00"), &awake, &s, riyadh());
        assert_eq!(
            (woke.health, woke.settle, woke.yesterday),
            (HealthPlan::Summary, Settle::Now, HealthPlan::Day)
        );
        // No sleep record by the end of the windows (no watch at night): read it anyway, once.
        let late = plan(at("10:30"), &ProfileState::default(), &s, riyadh());
        assert_eq!(late.settle, Settle::Now);
        let read_once = ProfileState {
            yesterday_fallback_read: true,
            ..ProfileState::default()
        };
        // A late wake-up: the sleep found at 11:30 still earns the final read, in that tick.
        let waking = plan(at("11:30"), &read_once, &s, riyadh());
        assert_eq!(
            (waking.health, waking.settle),
            (HealthPlan::Day, Settle::AfterSleep)
        );
        let woke_late = ProfileState {
            slept_today: true,
            ..read_once
        };
        assert_eq!(
            plan(at("12:30"), &woke_late, &s, riyadh()).settle,
            Settle::Now
        );
        // Once a day only.
        let settled = ProfileState {
            slept_today: true,
            yesterday_settled: true,
            ..ProfileState::default()
        };
        assert_eq!(
            plan(at("14:00"), &settled, &s, riyadh()).settle,
            Settle::Skip
        );
        // Without Connect, the summary alone (Personal API); without a key, nothing.
        let summary = plan(
            at("08:00"),
            &ProfileState {
                connect_paused: true,
                ..awake.clone()
            },
            &s,
            riyadh(),
        );
        assert_eq!(
            (summary.health, summary.settle, summary.yesterday),
            (HealthPlan::Summary, Settle::Now, HealthPlan::Summary)
        );
        let keyless = plan(
            at("08:00"),
            &ProfileState {
                personal_paused: true,
                ..awake
            },
            &s,
            riyadh(),
        );
        assert_eq!(
            (keyless.settle, keyless.yesterday),
            (Settle::Skip, HealthPlan::Skip)
        );
        // A night tick after midnight waits for the morning, even with night polling on.
        let nightly = SchedulerSettings {
            night_interval_minutes: 120,
            ..s.clone()
        };
        let night = plan(at("01:00"), &ProfileState::default(), &nightly, riyadh());
        assert_eq!(night.settle, Settle::AfterSleep);
        // Without morning windows the first tick of the day reads it.
        let windowless = SchedulerSettings {
            windows: vec![],
            ..s
        };
        assert_eq!(
            plan(at("05:00"), &ProfileState::default(), &windowless, riyadh()).settle,
            Settle::Now
        );
    }
}
