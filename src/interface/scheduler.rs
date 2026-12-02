//! src/interface/scheduler.rs composes background synchronization: one tick imports what the
//! policy plans through the full-sync step adapters (journaled with trigger `scheduler`),
//! pauses a credential Garmin refused until its file changes, runs the due-workout check and
//! stores the next tick. The HTTP server runs ticks for granted profiles on one OS thread that
//! shares the Garmin slot; `stride scheduler` shows the state and runs a tick by hand.

use super::{full_sync, network_gate::NetworkGate, output::Output};
use crate::{
    access::{AccessService, User},
    config::Settings,
    events::{CredentialKind, EventType, NewEvent, SqliteEvents},
    garmin::{GarminWeight, refused_credential},
    health::Date,
    history::{ActivityQuery, SqliteHistory},
    scheduler::{
        DueSession, HealthPlan, Mode, ProfileState, SchedulerState, SqliteScheduler, check_at,
        due_without_activity, local_date, next_run, plan,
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

/// The whole day until waking up, then weigh-ins only (the whole day if it was never stored).
struct TickHealth<'a> {
    settings: &'a Settings,
    secrets: &'a Secrets,
    weight_only: bool,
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
            (!self.weight_only)
                .then(|| full_sync::missing_login(self.settings))
                .flatten()
        })
    }
    fn import(&self, window: Window) -> Result<usize> {
        if self.weight_only {
            let source = GarminWeight::connect(
                &self.settings.garmin,
                self.secrets.require(KEY)?,
                self.settings.health.limits(),
            )?;
            let refreshed = super::health::service(self.settings)?.refresh_weight(
                &source,
                window.start,
                || stamp(Utc::now()),
            )?;
            if refreshed.is_some() {
                return Ok(1);
            }
        }
        full_sync::Health {
            settings: self.settings,
            secrets: self.secrets,
        }
        .import(window)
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
    let mut state = ProfileState {
        slept_today: events.exists(&format!("sleep_synced:{today}"))?,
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
    let planned = plan(now, &state, &settings.scheduler);
    let after_seq = last_seq(&events)?;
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
            weight_only: planned.health == HealthPlan::WeightOnly,
        };
        let coach = TickCoach(full_sync::Coach { settings });
        let mut sources: Vec<&dyn StepSource> = Vec::new();
        if planned.activities {
            sources.push(&activities);
        }
        if planned.strength {
            sources.push(&strength);
        }
        if planned.health != HealthPlan::Skip {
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
            if completed(Step::Coach)
                || completed(Step::Strength)
                || (completed(Step::Health) && planned.health == HealthPlan::Day)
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
    let saved = SchedulerState {
        last_tick_at: Some(at),
        next_tick_at: Some(stamp(next)),
        mode: if stopped { "yielded" } else { mode.as_str() }.into(),
        last_error: last_error.map(Into::into),
        failures: state.failures,
        last_coach_at,
        due_checked_on,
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
    while !stop.load(Ordering::SeqCst) {
        let now = Utc::now();
        let mut wake = now + Duration::minutes(1);
        match access.users() {
            Ok(users) => {
                for user in users.iter().filter(|u| u.enabled && u.background_sync) {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match turn(&profile_settings(settings, user), gate, stop, now) {
                        Ok(next) => wake = wake.min(next),
                        Err(error) => {
                            tracing::warn!(user = %user.name, error = %format!("{error:#}"), "background sync tick failed");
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
fn turn(
    settings: &Settings,
    gate: &Arc<NetworkGate>,
    stop: &AtomicBool,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>> {
    SqliteHistory::open(settings.database.clone())?;
    let store = SqliteScheduler::attach(settings.database.clone());
    if let Some(next) = store
        .load()?
        .and_then(|s| s.next_tick_at)
        .as_deref()
        .and_then(parse)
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
    let outcome = tick(settings, &secrets, Some(&key_file), now, &|| {
        stop.load(Ordering::SeqCst) || gate.yield_requested()
    })?;
    Ok(outcome
        .state
        .next_tick_at
        .as_deref()
        .and_then(parse)
        .unwrap_or(now + Duration::minutes(1)))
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
