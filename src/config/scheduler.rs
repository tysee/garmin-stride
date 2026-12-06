//! src/config/scheduler.rs defines the optional background-sync schedule: an IANA time zone,
//! local morning windows, day and night intervals, jitter, the Coach cadence and the
//! per-weekday time at which a scheduled Coach session without an activity is reported, and
//! optional extra ticks at fixed local times.
//! Every field has a default, so configurations written before the scheduler keep loading.

use anyhow::{Context, Result, ensure};
use chrono::{NaiveTime, Weekday};
use serde::{Deserialize, Serialize};

/// Background synchronization; it also needs each profile's `background_sync` grant.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct SchedulerSettings {
    pub enabled: bool,
    /// IANA zone name for every local time below, e.g. "Asia/Riyadh" or "Europe/Berlin".
    pub timezone: String,
    /// Interval outside the windows and after waking up.
    pub day_interval_minutes: u32,
    /// Interval between night_from and night_to; 0 pauses background sync at night.
    pub night_interval_minutes: u32,
    pub night_from: LocalTime,
    pub night_to: LocalTime,
    /// Lower bound for every interval, including backoff and jitter.
    pub min_interval_minutes: u32,
    /// Random spread of each interval, plus or minus this percentage.
    pub jitter_percent: u32,
    /// How often the current Coach week is re-imported.
    pub coach_interval_minutes: u32,
    pub windows: Vec<WindowSettings>,
    /// Local times of extra ticks every day, e.g. an evening review: the next tick never
    /// waits past one, even at night or in backoff. A time missed while the server was down
    /// runs at once when it is back.
    pub extra_ticks: Vec<LocalTime>,
    pub due: DueSettings,
}
impl Default for SchedulerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            timezone: "Asia/Riyadh".into(),
            day_interval_minutes: 60,
            night_interval_minutes: 0,
            night_from: LocalTime::hm(23, 0),
            night_to: LocalTime::hm(5, 0),
            min_interval_minutes: 5,
            jitter_percent: 10,
            coach_interval_minutes: 120,
            windows: vec![WindowSettings {
                from: LocalTime::hm(5, 30),
                to: LocalTime::hm(10, 30),
                interval_minutes: 15,
            }],
            extra_ticks: Vec::new(),
            due: DueSettings::default(),
        }
    }
}

/// A local window polled more often until the day's sleep is synced (the user woke up).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSettings {
    pub from: LocalTime,
    pub to: LocalTime,
    pub interval_minutes: u32,
}

/// Local check time per weekday for `workout_due_no_activity`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct DueSettings {
    pub sun: LocalTime,
    pub mon: LocalTime,
    pub tue: LocalTime,
    pub wed: LocalTime,
    pub thu: LocalTime,
    pub fri: LocalTime,
    pub sat: LocalTime,
}
impl Default for DueSettings {
    fn default() -> Self {
        let evening = LocalTime::hm(21, 0);
        let midday = LocalTime::hm(13, 0);
        Self {
            sun: evening,
            mon: evening,
            tue: evening,
            wed: evening,
            thu: evening,
            fri: midday,
            sat: midday,
        }
    }
}
impl DueSettings {
    pub fn at(&self, day: Weekday) -> NaiveTime {
        match day {
            Weekday::Sun => self.sun,
            Weekday::Mon => self.mon,
            Weekday::Tue => self.tue,
            Weekday::Wed => self.wed,
            Weekday::Thu => self.thu,
            Weekday::Fri => self.fri,
            Weekday::Sat => self.sat,
        }
        .0
    }
}

/// A wall-clock time written as "HH:MM".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalTime(pub NaiveTime);
impl LocalTime {
    fn hm(hour: u32, minute: u32) -> Self {
        Self(NaiveTime::from_hms_opt(hour, minute, 0).unwrap_or_default())
    }
}
impl Serialize for LocalTime {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.format("%H:%M").to_string())
    }
}
impl<'de> Deserialize<'de> for LocalTime {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        NaiveTime::parse_from_str(&text, "%H:%M")
            .map(Self)
            .map_err(|_| serde::de::Error::custom("expected a local time as HH:MM"))
    }
}

impl SchedulerSettings {
    /// The configured zone; validation guarantees it parses.
    pub fn zone(&self) -> Result<chrono_tz::Tz> {
        self.timezone
            .parse::<chrono_tz::Tz>()
            .ok()
            .context("scheduler.timezone must be an IANA zone name such as Asia/Riyadh")
    }
    pub(super) fn validate(&self) -> Result<()> {
        self.zone()?;
        ensure!(
            (1..=1440).contains(&self.min_interval_minutes),
            "scheduler.min_interval_minutes must be 1..=1440"
        );
        let interval = |value: u32| (self.min_interval_minutes..=1440).contains(&value);
        ensure!(
            interval(self.day_interval_minutes),
            "scheduler.day_interval_minutes must be min_interval_minutes..=1440"
        );
        ensure!(
            self.night_interval_minutes == 0 || interval(self.night_interval_minutes),
            "scheduler.night_interval_minutes must be 0 (off) or min_interval_minutes..=1440"
        );
        ensure!(
            self.night_from != self.night_to,
            "scheduler.night_from and night_to must differ"
        );
        ensure!(
            self.jitter_percent <= 50,
            "scheduler.jitter_percent must be 0..=50"
        );
        ensure!(
            interval(self.coach_interval_minutes),
            "scheduler.coach_interval_minutes must be min_interval_minutes..=1440"
        );
        ensure!(
            self.windows.len() <= 8,
            "scheduler.windows allows at most 8 entries"
        );
        ensure!(
            self.extra_ticks.len() <= 24,
            "scheduler.extra_ticks allows at most 24 times"
        );
        let mut times = self.extra_ticks.clone();
        times.sort();
        times.dedup();
        ensure!(
            times.len() == self.extra_ticks.len(),
            "scheduler.extra_ticks must not repeat a time"
        );
        for window in &self.windows {
            ensure!(
                window.from < window.to,
                "each scheduler window must end after it starts on the same day"
            );
            ensure!(
                interval(window.interval_minutes),
                "scheduler window interval_minutes must be min_interval_minutes..=1440"
            );
        }
        Ok(())
    }
}
