//! src/interface/scheduler.rs composes background synchronization: one tick imports what the
//! policy plans through the full-sync step adapters (journaled with trigger `scheduler`),
//! pauses a credential Garmin refused until its file changes, reads yesterday's health a final
//! time once a day, runs the due-workout check and stores the next tick. The HTTP server runs
//! ticks for granted profiles on one OS thread that shares the Garmin slot; `stride scheduler`
//! shows the state and runs a tick by hand.

use super::{full_sync, log_fields, network_gate::NetworkGate, output::Output};
use crate::{
    access::{AccessService, User},
    config::Settings,
    events::{CredentialKind, EventType, NewEvent, SqliteEvents},
    garmin::{GarminHealth, GarminSummary, refused_credential},
    health::{Date, HealthError, Metric, NightSleep, Section, SectionSource},
    history::{ActivityQuery, SqliteHistory},
    scheduler::{
        DueSession, HealthPlan, Mode, ProfileState, SchedulerState, Settle, SqliteScheduler,
        check_at, due_without_activity, extra_tick, local_date, morning_over, next_run, plan,
    },
    secrets::Secrets,
    sync::{
        Period, Progress, RunState, SqliteSyncJournal, Step, StepSource, StepState, SyncReport,
        SyncService, Window,
    },
    workouts::coach::{
        Window as CoachWindow,
        calendar::{CalendarAction, CalendarWriteState},
    },
};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, Utc};
use clap::Subcommand;
use serde_json::json;
use std::{
    cell::{Cell, OnceCell},
    ops::ControlFlow,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

const KEY: &str = "GARMIN_PERSONAL_API_KEY";

#[derive(Subcommand)]
pub(super) enum SchedulerCommand {
    /// Show this profile's background-sync state: mode, last and next tick, last error code.
    Status,
    /// Run one background tick now, as the HTTP server's scheduler would, ignoring its timetable.
    Tick {
        /// Pretend the tick runs at this RFC 3339 instant (tests and diagnostics).
        #[arg(long, hide = true)]
        at: Option<DateTime<Utc>>,
    },
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn parse(at: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(at)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Size and modification time of a credential file: a login or a new key changes it.
fn fingerprint(path: Option<&Path>) -> Option<String> {
    let meta = std::fs::symlink_metadata(path?).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!("{}:{}", modified.as_nanos(), meta.len()))
}

/// A random spread in -1.0..=1.0 for the next interval.
fn jitter() -> f64 {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 4];
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        return 0.0;
    }
    f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX) * 2.0 - 1.0
}

/// One registered profile: the server's network policy with the user's own paths.
pub(super) fn profile_settings(server: &Settings, user: &User) -> Settings {
    let mut settings = server.clone();
    settings.database.path = user.database_path.clone();
    settings.garmin_auth.session_path = user.session_path.clone();
    settings
}

// --- step adapters: the full-sync ones, bounded to what a tick needs ---

/// Yesterday and today: a late activity is listed under the day it started.
struct TickActivities<'a>(full_sync::Activities<'a>);
impl StepSource for TickActivities<'_> {
    fn step(&self) -> Step {
        Step::Activities
    }
    fn window_days(&self) -> usize {
        1
    }
    fn unavailable(&self) -> Option<String> {
        self.0.unavailable()
    }
    fn import(&self, window: Window) -> Result<usize> {
        let start = window.start.back(1).context("date before the calendar")?;
        self.0.import(Window { start, ..window })
    }
}

/// Sets only when this tick stored a new strength activity.
struct TickStrength<'a> {
    inner: full_sync::Strength<'a>,
    events: &'a SqliteEvents,
    after_seq: u64,
}
impl StepSource for TickStrength<'_> {
    fn step(&self) -> Step {
        Step::Strength
    }
    fn window_days(&self) -> usize {
        1
    }
    fn unavailable(&self) -> Option<String> {
        let new_strength =
            self.events
                .page(self.after_seq, crate::events::MAX_EVENT_PAGE, None)
                .map(|page| {
                    page.iter().any(|e| {
                        e.kind == EventType::ActivityCreated
                            && e.data.sport.as_deref().is_some_and(|s| {
                                crate::scheduler::sport_family(s) == Some("strength")
                            })
                    })
                })
                .unwrap_or(false);
        if new_strength {
            self.inner.unavailable()
        } else {
            Some("no new strength activity".into())
        }
    }
    fn import(&self, window: Window) -> Result<usize> {
        let start = window.start.back(1).context("date before the calendar")?;
        self.inner.import(Window { start, ..window })
    }
}

/// The datasets a summary refresh reads: they change during the day and need no Connect.
const SUMMARY: [Metric; 2] = [Metric::Daily, Metric::Weight];

/// One Garmin connection for a tick's health reads, opened on first use: a whole-day client
/// when either day is read in full (it also serves summaries), else a Personal API client.
struct LazyGarmin<'a> {
    settings: &'a Settings,
    secrets: &'a Secrets,
    full: bool,
    cell: OnceCell<Result<LazyClient, String>>,
}
enum LazyClient {
    Day(Box<GarminHealth>),
    Summary(Box<GarminSummary>),
}
impl LazyGarmin<'_> {
    fn client(&self) -> Result<&LazyClient> {
        let opened = self.cell.get_or_init(|| {
            let key = self.secrets.require(KEY).map_err(|e| format!("{e:#}"))?;
            let limits = self.settings.health.limits();
            if self.full {
                GarminHealth::connect(self.settings, key, limits)
                    .map(|client| LazyClient::Day(Box::new(client)))
            } else {
                GarminSummary::connect(&self.settings.garmin, key, limits)
                    .map(|client| LazyClient::Summary(Box::new(client)))
            }
            .map_err(|e| format!("{e:#}"))
        });
        opened.as_ref().map_err(|e| anyhow::anyhow!("{e}"))
    }
    fn day(&self) -> Result<&GarminHealth> {
        match self.client()? {
            LazyClient::Day(client) => Ok(client),
            LazyClient::Summary(_) => anyhow::bail!("a whole-day read was not planned"),
        }
    }
}
impl SectionSource for LazyGarmin<'_> {
    fn section(&self, date: Date, metric: Metric) -> Result<Section, HealthError> {
        match self
            .client()
            .map_err(|e| HealthError::Upstream(format!("{e:#}")))?
        {
            LazyClient::Day(client) => client.section(date, metric),
            LazyClient::Summary(client) => client.section(date, metric),
        }
    }
}

/// Today's health: the whole day until waking up, then the daily summary and weigh-ins (the
/// whole day if it was never stored). Then, once a day, yesterday's final read: after this
/// tick's import of today found the night's sleep, or as the policy says.
struct TickHealth<'a> {
    settings: &'a Settings,
    secrets: &'a Secrets,
    events: &'a SqliteEvents,
    today: HealthPlan,
    yesterday: HealthPlan,
    settle: Settle,
    /// Set when yesterday's final read ran in this tick.
    settled: &'a Cell<bool>,
}
impl TickHealth<'_> {
    fn read(
        &self,
        garmin: &LazyGarmin<'_>,
        date: Date,
        plan: HealthPlan,
        whole_if_missing: bool,
    ) -> Result<usize> {
        let service = super::health::service(self.settings)?;
        let clock = || stamp(Utc::now());
        match plan {
            HealthPlan::Skip => Ok(0),
            HealthPlan::Day => {
                service.sync_day(garmin.day()?, date, clock)?;
                Ok(1)
            }
            HealthPlan::Summary => match service.refresh_sections(garmin, date, &SUMMARY, clock)? {
                Some(_) => Ok(1),
                None if whole_if_missing => full_sync::Health {
                    settings: self.settings,
                    secrets: self.secrets,
                }
                .import(Window {
                    start: date,
                    end: date,
                }),
                // Only a stored day is refreshed; a past day never stored is a backfill.
                None => Ok(0),
            },
        }
    }
}
impl StepSource for TickHealth<'_> {
    fn step(&self) -> Step {
        Step::Health
    }
    fn window_days(&self) -> usize {
        1
    }
    fn unavailable(&self) -> Option<String> {
        full_sync::missing_key(self.secrets).or_else(|| {
            (self.today == HealthPlan::Day || self.yesterday == HealthPlan::Day)
                .then(|| full_sync::missing_login(self.settings))
                .flatten()
        })
    }
    fn import(&self, window: Window) -> Result<usize> {
        let garmin = LazyGarmin {
            settings: self.settings,
            secrets: self.secrets,
            full: self.today == HealthPlan::Day || self.yesterday == HealthPlan::Day,
            cell: OnceCell::new(),
        };
        let today = window.start;
        let mut saved = self.read(&garmin, today, self.today, true)?;
        let settle = match self.settle {
            Settle::Skip => false,
            Settle::Now => true,
            Settle::AfterSleep => self.events.exists(&format!("sleep_synced:{today}"))?,
        };
        if settle {
            let yesterday = today.back(1).context("date before the calendar")?;
            saved += self.read(&garmin, yesterday, self.yesterday, false)?;
            self.settled.set(true);
        }
        Ok(saved)
    }
}

/// The Monday-to-Sunday week containing today, the window people import by hand too.
struct TickCoach<'a>(full_sync::Coach<'a>);
impl StepSource for TickCoach<'_> {
    fn step(&self) -> Step {
        Step::Coach
    }
    fn window_days(&self) -> usize {
        1
    }
    fn unavailable(&self) -> Option<String> {
        self.0.unavailable()
    }
    fn import(&self, window: Window) -> Result<usize> {
        let week = CoachWindow::week_containing(window.start)?;
        self.0.import(Window {
            start: week.start,
            end: week.end,
        })
    }
}

// --- one tick ---

/// What one tick did.
pub(super) struct TickOutcome {
    pub report: Option<SyncReport>,
    pub state: SchedulerState,
    pub due_events: usize,
    pub refused: Option<CredentialKind>,
}

/// Run one tick for a profile at `now`. `stop` is asked before every window; true ends the
/// tick early (server shutdown, or a user's MCP request waiting for the Garmin slot).
pub(super) fn tick(
    settings: &Settings,
    secrets: &Secrets,
    key_file: Option<&Path>,
    now: DateTime<Utc>,
    stop: &dyn Fn() -> bool,
) -> Result<TickOutcome> {
    let zone = settings.scheduler.zone()?;
    let today = local_date(zone, now);
    let date: Date = today.into();
    SqliteHistory::open(settings.database.clone())?;
    let events = SqliteEvents::attach(settings.database.clone());
    let store = SqliteScheduler::attach(settings.database.clone());
    let previous = store.load()?.unwrap_or_default();
    let prints = [
        (CredentialKind::PersonalKey, fingerprint(key_file)),
        (
            CredentialKind::ConnectSession,
            fingerprint(Some(&settings.garmin_auth.session_path)),
        ),
    ];
    let print = |kind: CredentialKind| {
        prints
            .iter()
            .find(|(k, _)| *k == kind)
            .and_then(|(_, p)| p.clone())
    };
    // Paused until the credential file changes: a login or a new key is worth one more try.
    let paused = |kind: CredentialKind| -> Result<bool> {
        Ok(events
            .credential(kind)?
            .is_some_and(|c| c.expired && c.fingerprint == print(kind)))
    };
    let checked_today = previous.due_checked_on.as_deref() == Some(today.to_string().as_str());
    let due_checks = if checked_today {
        Vec::new()
    } else {
        due_sessions(settings, date)?
            .then(|| check_at(&settings.scheduler, zone, today))
            .flatten()
            .into_iter()
            .collect()
    };
    let yesterday = today - Duration::days(1);
    let mut state = ProfileState {
        slept_today: events.exists(&format!("sleep_synced:{today}"))?,
        yesterday_settled: previous.settled_on.as_deref() == Some(yesterday.to_string().as_str()),
        yesterday_fallback_read: previous.fallback_read_on.as_deref()
            == Some(yesterday.to_string().as_str()),
        failures: previous.failures,
        last_coach_at: previous.last_coach_at.as_deref().and_then(parse),
        coach_changed: match &previous.last_coach_at {
            Some(at) => events.stride_coach_change_since(at)?,
            None => false,
        },
        connect_paused: paused(CredentialKind::ConnectSession)?,
        personal_paused: paused(CredentialKind::PersonalKey)?,
        due_checks,
    };
    let planned = plan(now, &state, &settings.scheduler, zone);
    let after_seq = last_seq(&events)?;
    let settled = Cell::new(false);
    let _ = refused_credential();
    let report = if planned.is_empty() {
        None
    } else {
        let activities = TickActivities(full_sync::Activities { settings, secrets });
        let strength = TickStrength {
            inner: full_sync::Strength { settings, secrets },
            events: &events,
            after_seq,
        };
        let health = TickHealth {
            settings,
            secrets,
            events: &events,
            today: planned.health,
            yesterday: planned.yesterday,
            settle: planned.settle,
            settled: &settled,
        };
        let coach = TickCoach(full_sync::Coach { settings });
        let mut sources: Vec<&dyn StepSource> = Vec::new();
        if planned.activities {
            sources.push(&activities);
        }
        if planned.strength {
            sources.push(&strength);
        }
        if planned.health != HealthPlan::Skip || planned.settle != Settle::Skip {
            sources.push(&health);
        }
        if planned.coach {
            sources.push(&coach);
        }
        let journal = SqliteSyncJournal::open(settings.database.clone())?;
        let clock = || stamp(Utc::now());
        Some(SyncService::new(&journal).scheduled(
            Period::new(date, date)?,
            &sources,
            &clock,
            &mut |progress| match progress {
                Progress::Starting { .. } if stop() => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            },
        )?)
    };
    let refused = refused_credential();
    let completed = |step: Step| {
        report.as_ref().is_some_and(|r| {
            r.steps
                .iter()
                .any(|s| s.step == step && s.state == StepState::Complete)
        })
    };
    let at = stamp(now);
    match refused {
        Some(kind) => {
            events.credential_failed(kind, print(kind).as_deref(), &at)?;
        }
        None => {
            // A completed step proves the credentials it used.
            if completed(Step::Activities) || completed(Step::Health) {
                events.credential_ok(CredentialKind::PersonalKey, &at)?;
            }
            let whole_day = planned.health == HealthPlan::Day
                || (planned.yesterday == HealthPlan::Day && settled.get());
            if completed(Step::Coach)
                || completed(Step::Strength)
                || (completed(Step::Health) && whole_day)
            {
                events.credential_ok(CredentialKind::ConnectSession, &at)?;
            }
        }
    }
    let stopped = report
        .as_ref()
        .is_some_and(|r| r.state == RunState::Stopped);
    let failed: Vec<&str> = report
        .iter()
        .flat_map(|r| &r.steps)
        .filter_map(|s| match &s.state {
            StepState::Failed { reason } | StepState::Partial { reason } => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    // The check needs this tick's fresh activities and Coach week; otherwise it waits.
    let mut due_events = 0;
    let mut due_checked_on = previous.due_checked_on.clone();
    if planned.due_check && completed(Step::Activities) && completed(Step::Coach) {
        due_events = check_due(settings, &events, zone, today, &at)?;
        due_checked_on = Some(today.to_string());
        state.due_checks.clear();
    }
    let last_error = if refused.is_some() {
        Some("garmin_credential_refused")
    } else if failed
        .iter()
        .any(|r| r.contains("429") || r.contains("rate limit"))
    {
        Some("garmin_rate_limited")
    } else if !failed.is_empty() {
        Some("garmin_unavailable")
    } else {
        None
    };
    state.failures = if !failed.is_empty() && refused.is_none() {
        previous.failures.saturating_add(1)
    } else {
        0
    };
    // A sleep window Garmin still calls tentative is not waking up while the morning windows
    // run; once they are over it is the night there is, and it counts.
    if !events.exists(&format!("sleep_synced:{today}"))?
        && morning_over(now, &settings.scheduler, zone)
        && super::health::service(settings)?
            .days(date, date)?
            .iter()
            .any(|day| day.night_sleep() == NightSleep::Tentative)
    {
        events.record_one(&NewEvent::sleep_synced(&today.to_string(), &at))?;
    }
    state.slept_today = events.exists(&format!("sleep_synced:{today}"))?;
    state.coach_changed = false;
    state.connect_paused = paused(CredentialKind::ConnectSession)?;
    state.personal_paused = paused(CredentialKind::PersonalKey)?;
    let last_coach_at = if completed(Step::Coach) {
        Some(at.clone())
    } else {
        previous.last_coach_at.clone()
    };
    let (next, mode) = if stopped {
        (now + Duration::minutes(1), Mode::Day)
    } else {
        next_run(now, &state, &settings.scheduler, zone, jitter())
    };
    // Only a read made after today's sleep was synced is final; an earlier one is a fallback.
    let (mut settled_on, mut fallback_read_on) = (
        previous.settled_on.clone(),
        previous.fallback_read_on.clone(),
    );
    if completed(Step::Health) && settled.get() {
        if state.slept_today {
            settled_on = Some(yesterday.to_string());
        } else {
            fallback_read_on = Some(yesterday.to_string());
        }
    }
    let saved = SchedulerState {
        last_tick_at: Some(at),
        next_tick_at: Some(stamp(next)),
        mode: if stopped { "yielded" } else { mode.as_str() }.into(),
        last_error: last_error.map(Into::into),
        failures: state.failures,
        last_coach_at,
        due_checked_on,
        settled_on,
        fallback_read_on,
    };
    store.save(&saved)?;
    events.prune(now)?;
    Ok(TickOutcome {
        report,
        state: saved,
        due_events,
        refused,
    })
}

/// The newest event's sequence number, 0 for an empty journal.
fn last_seq(events: &SqliteEvents) -> Result<u64> {
    let mut after = 0;
    loop {
        let page = events.page(after, crate::events::MAX_EVENT_PAGE, None)?;
        match page.last() {
            Some(last) if page.len() == crate::events::MAX_EVENT_PAGE => after = last.seq,
            Some(last) => return Ok(last.seq),
            None => return Ok(after),
        }
    }
}

/// Whether the stored Coach week holds a session today that Garmin has not linked yet.
fn due_sessions(settings: &Settings, date: Date) -> Result<bool> {
    let window = CoachWindow::week_containing(date)?;
    Ok(super::workouts::service(settings)?
        .coach(window)?
        .is_some_and(|snapshot| {
            snapshot
                .sessions
                .iter()
                .any(|s| s.date == date && s.associated_activity_id.is_none())
        }))
}

/// Record `workout_due_no_activity` for each of today's sessions still due; returns how many
/// new events were recorded (a session already reported today is not reported again).
fn check_due(
    settings: &Settings,
    events: &SqliteEvents,
    zone: chrono_tz::Tz,
    today: NaiveDate,
    at: &str,
) -> Result<usize> {
    let date: Date = today.into();
    let window = CoachWindow::week_containing(date)?;
    let workouts = super::workouts::service(settings)?;
    let Some(snapshot) = workouts.coach(window)? else {
        return Ok(0);
    };
    let reschedules = workouts.coach_reschedules(window)?;
    let writes = workouts.coach_calendar_writes(window)?;
    // Activities are stored with UTC starts; the day is the zone's calendar date.
    let page = super::cli::history(settings)?.search(&ActivityQuery {
        start: Some(today - Duration::days(1)),
        end: Some(today + Duration::days(1)),
        sport: None,
        name: None,
        limit: settings.history.max_page_size.min(100),
        offset: 0,
    })?;
    let sports: Vec<String> = page
        .activities
        .into_iter()
        .filter(|a| parse(&a.started_at).is_some_and(|t| local_date(zone, t) == today))
        .map(|a| a.sport)
        .collect();
    let mut recorded = 0;
    for session in snapshot.sessions.iter().filter(|s| s.date == date) {
        use crate::workouts::coach::RescheduleState;
        let moved = reschedules.iter().any(|r| {
            r.schedule_id == session.schedule_id
                && (r.state == RescheduleState::Moving
                    || (r.state == RescheduleState::Moved && r.from == date))
        });
        let removed = writes.iter().any(|w| {
            w.action == CalendarAction::Unschedule
                && w.schedule_id == Some(session.schedule_id)
                && matches!(
                    w.state,
                    CalendarWriteState::Pending | CalendarWriteState::Applied
                )
        });
        let due = DueSession {
            schedule_id: session.schedule_id,
            workout_id: session.workout.id,
            sport: session.workout.sport.clone(),
            linked_activity: session.associated_activity_id.is_some(),
            moved_or_removed: moved || removed,
        };
        if due_without_activity(&due, &sports)
            && events.record_one(&NewEvent::workout_due_no_activity(
                session.schedule_id,
                &today.to_string(),
                session.workout.id,
                at,
            ))?
        {
            recorded += 1;
        }
    }
    Ok(recorded)
}

// --- the HTTP server's scheduler thread ---

/// The background thread of `serve --transport http`; stopping it waits for the current window.
pub(super) struct Background {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Background {
    /// Start only when `[scheduler] enabled`; each profile also needs its `background_sync` grant.
    pub(super) fn start(
        settings: &Settings,
        access: AccessService,
        gate: Arc<NetworkGate>,
    ) -> Result<Option<Self>> {
        if !settings.scheduler.enabled {
            return Ok(None);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let settings = settings.clone();
        let thread = std::thread::Builder::new()
            .name("stride-scheduler".into())
            .spawn(move || run(&settings, &access, &gate, &flag))
            .context("starting the background scheduler")?;
        tracing::info!("background scheduler started");
        Ok(Some(Self {
            stop,
            thread: Some(thread),
        }))
    }
    pub(super) fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            if thread.join().is_err() {
                tracing::error!("background scheduler stopped abnormally");
            }
        }
    }
}

fn run(settings: &Settings, access: &AccessService, gate: &Arc<NetworkGate>, stop: &AtomicBool) {
    // The last successful tick of each profile seen by this process, for the tick summary.
    let mut successes = std::collections::HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        let now = Utc::now();
        let mut wake = now + Duration::minutes(1);
        match access.users() {
            Ok(users) => {
                for user in users.iter().filter(|u| u.enabled && u.background_sync) {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    // A panic in one profile's tick must not end background sync for good.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        turn(
                            &profile_settings(settings, user),
                            &user.name,
                            gate,
                            stop,
                            now,
                            &mut successes,
                        )
                    }));
                    match result {
                        Ok(Ok(next)) => wake = wake.min(next),
                        Ok(Err(error)) => {
                            tracing::warn!(
                                user = %user.name,
                                failure = if log_fields::is_storage(&error) { "storage" } else { "other" },
                                error_kind = %log_fields::error_kind(&error),
                                "background sync tick failed"
                            );
                        }
                        Err(_) => {
                            tracing::error!(user = %user.name, "background sync tick panicked; retrying in a minute");
                        }
                    }
                }
            }
            Err(_) => tracing::error!("access registry unavailable to the background scheduler"),
        }
        let wait = (wake - Utc::now()).to_std().unwrap_or_default().clamp(
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(60),
        );
        std::thread::park_timeout(wait);
    }
    tracing::info!("background scheduler stopped");
}

/// One profile's turn: tick when due and the Garmin slot is free; returns the next due time.
/// The due time is stored, and compared with the wall clock at least once a minute, so a
/// restarted or restored process keeps the timetable and runs a missed tick at once.
fn turn(
    settings: &Settings,
    user: &str,
    gate: &Arc<NetworkGate>,
    stop: &AtomicBool,
    now: DateTime<Utc>,
    successes: &mut std::collections::HashMap<String, DateTime<Utc>>,
) -> Result<DateTime<Utc>> {
    SqliteHistory::open(settings.database.clone())?;
    let store = SqliteScheduler::attach(settings.database.clone());
    let previous = store.load()?.unwrap_or_default();
    let due = previous.next_tick_at.as_deref().and_then(parse);
    // Before this process saw a tick, a stored tick without an error is the last success.
    if !successes.contains_key(user)
        && previous.last_error.is_none()
        && let Some(at) = previous.last_tick_at.as_deref().and_then(parse)
    {
        successes.insert(user.to_owned(), at);
    }
    if let Some(next) = due
        && next > now
    {
        return Ok(next);
    }
    // A user's Garmin operation is running or waiting: try again in a minute.
    let Some(_permit) = gate.try_background() else {
        return Ok(now + Duration::minutes(1));
    };
    let key_file = crate::secrets::profile_key_path(&settings.database.path)?;
    let secrets = if key_file.try_exists()? {
        Secrets::from_file(&key_file)?
    } else {
        Secrets::none()
    };
    let zone = settings.scheduler.zone()?;
    let extra = due.and_then(|at| extra_tick(at, &settings.scheduler, zone));
    tracing::info!(
        user = %user,
        due_at = %due.map(stamp).unwrap_or_else(|| "first".into()),
        late_minutes = due.map_or(0, |at| (now - at).num_minutes()),
        extra_tick = %extra.map(|t| t.format("%H:%M").to_string()).unwrap_or_default(),
        "background tick started"
    );
    let started = std::time::Instant::now();
    let _ = crate::garmin::last_failure();
    let outcome = match tick(settings, &secrets, Some(&key_file), now, &|| {
        stop.load(Ordering::SeqCst) || gate.yield_requested()
    }) {
        Ok(outcome) => outcome,
        Err(error) => {
            // Nothing was recorded: the stored streak stays, and the tick runs again in a minute.
            tracing::warn!(
                user = %user,
                mode = %previous.mode,
                duration_ms = log_fields::elapsed_ms(started),
                failure = if log_fields::is_storage(&error) { "storage" } else { "other" },
                error_kind = %log_fields::error_kind(&error),
                consecutive_failures = previous.failures.saturating_add(1),
                since_last_success_s = successes.get(user).map(|at| (Utc::now() - *at).num_seconds()),
                error = "tick_failed",
                "background tick finished"
            );
            return Ok(now + Duration::minutes(1));
        }
    };
    let finished = Utc::now();
    if outcome.state.last_error.is_none() {
        successes.insert(user.to_owned(), finished);
    }
    log_finished(
        user,
        &outcome,
        log_fields::elapsed_ms(started),
        successes.get(user).map(|at| (finished - *at).num_seconds()),
    );
    Ok(outcome
        .state
        .next_tick_at
        .as_deref()
        .and_then(parse)
        .unwrap_or(now + Duration::minutes(1)))
}

/// The tick summary: INFO after a clean tick, WARN with the failure's code otherwise. Counts,
/// codes and times only: never Garmin text, health values, paths or credentials.
fn log_finished(
    user: &str,
    outcome: &TickOutcome,
    duration_ms: u64,
    since_last_success_s: Option<i64>,
) {
    let saved = |step: Step| {
        outcome.report.as_ref().map_or(0, |r| {
            r.steps
                .iter()
                .filter(|s| s.step == step)
                .map(|s| s.saved)
                .sum::<usize>()
        })
    };
    let state = &outcome.state;
    let call = crate::garmin::last_failure();
    let failure = match state.last_error.as_deref() {
        None => None,
        Some("garmin_credential_refused") => Some("auth"),
        Some(_) => Some(call.map_or("other", |c| c.failure.as_str())),
    };
    macro_rules! finished {
        ($level:ident) => {
            tracing::$level!(
                user = %user,
                mode = %state.mode,
                duration_ms,
                failure,
                http_status = call.and_then(|c| c.http_status),
                consecutive_failures = state.failures,
                since_last_success_s,
                next_tick_at = %state.next_tick_at.as_deref().unwrap_or(""),
                activities_saved = saved(Step::Activities),
                strength_saved = saved(Step::Strength),
                health_saved = saved(Step::Health),
                coach_saved = saved(Step::Coach),
                due_events = outcome.due_events,
                error = %state.last_error.as_deref().unwrap_or(""),
                "background tick finished"
            )
        };
    }
    if failure.is_some() {
        finished!(warn);
    } else {
        finished!(info);
    }
}

// --- CLI ---

pub(super) fn status_value(settings: &Settings, enabled: bool) -> Result<serde_json::Value> {
    let state = SqliteScheduler::attach(settings.database.clone()).load()?;
    Ok(json!({
        "enabled": enabled,
        "mode": state.as_ref().map_or(if enabled { "waiting" } else { "off" }, |s| s.mode.as_str()),
        "last_tick_at": state.as_ref().and_then(|s| s.last_tick_at.clone()),
        "next_tick_at": state.as_ref().and_then(|s| s.next_tick_at.clone()),
        "last_error": state.as_ref().and_then(|s| s.last_error.clone()),
    }))
}

pub(super) fn run_command(
    action: SchedulerCommand,
    settings: &Settings,
    secrets: &Secrets,
    key_file: Option<&Path>,
    output: Output<'_>,
) -> Result<()> {
    SqliteHistory::open(settings.database.clone())?;
    match action {
        SchedulerCommand::Status => {
            let mut value = status_value(settings, settings.scheduler.enabled)?;
            value["timezone"] = json!(settings.scheduler.timezone);
            let text = format!(
                "Background sync {} ({}), mode {}, last tick {}, next tick {}{}",
                if settings.scheduler.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                settings.scheduler.timezone,
                value["mode"].as_str().unwrap_or("-"),
                value["last_tick_at"].as_str().unwrap_or("never"),
                value["next_tick_at"].as_str().unwrap_or("-"),
                value["last_error"]
                    .as_str()
                    .map(|e| format!(", last error {e}"))
                    .unwrap_or_default()
            );
            output.message(&value, &text)
        }
        SchedulerCommand::Tick { at } => {
            let outcome = tick(
                settings,
                secrets,
                key_file,
                at.unwrap_or_else(Utc::now),
                &|| false,
            )?;
            let value = json!({
                "run": outcome.report.as_ref().map(super::full_sync::to_json),
                "due_events": outcome.due_events,
                "credential_refused": outcome.refused.map(CredentialKind::as_str),
                "mode": outcome.state.mode,
                "next_tick_at": outcome.state.next_tick_at,
                "last_error": outcome.state.last_error,
            });
            let text = match &outcome.report {
                Some(report) => {
                    let mut text =
                        format!("Background tick {}: {}", report.period, report.state.key());
                    for step in &report.steps {
                        let state = match &step.state {
                            StepState::Complete => format!("complete, {} saved", step.saved),
                            StepState::Partial { reason } => format!("partial: {reason}"),
                            StepState::Failed { reason } => format!("failed: {reason}"),
                            StepState::Skipped { reason } => format!("skipped: {reason}"),
                        };
                        text.push_str(&format!("\n{:<14} {state}", step.step.label()));
                    }
                    text
                }
                None => "Nothing to import at this tick.".into(),
            };
            output.message(
                &value,
                &format!(
                    "{text}\nNext tick {} ({})",
                    outcome.state.next_tick_at.as_deref().unwrap_or("-"),
                    outcome.state.mode
                ),
            )
        }
    }
}
