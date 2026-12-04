//! tests/cases/events.rs covers the event journal (issue #8): facts are recorded in the same
//! transaction as the data, once per fact across re-syncs, only for recent data, with a
//! whitelisted payload, ordered paging over MCP and the CLI, and operator retry and prune.

use crate::common::{Fixture, mcp::HttpMcp};
use anyhow::{Context, Result};
use garmin_stride::{
    events::{CredentialKind, EventState, NewEvent, SqliteEvents},
    health::{
        Dataset, Date, DayImport, HealthError, HealthService, HealthSource, Measurement, Metric,
        Record, Section, SqliteHealth, Value as Scalar,
    },
    history::{
        Activity, ActivityPageSource, ActivityPeriod, HistoryError, HistoryService, SqliteHistory,
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

const NOW: &str = "2026-12-02T17:00:00.000Z";

struct Page(Vec<Activity>);
impl ActivityPageSource for Page {
    fn page(
        &self,
        _: Option<ActivityPeriod>,
        _: usize,
        _: usize,
    ) -> Result<Vec<Activity>, HistoryError> {
        Ok(self.0.clone())
    }
}
fn activity(id: &str, started_at: &str) -> Activity {
    Activity {
        garmin_id: id.into(),
        name: "Private name never in events".into(),
        sport: "running".into(),
        started_at: started_at.into(),
        duration_seconds: 1800.0,
        distance_meters: Some(5000.0),
        details: None,
    }
}
fn journal(fixture: &Fixture) -> SqliteEvents {
    SqliteEvents::attach(fixture.settings.database.clone())
}
fn cli(fixture: &Fixture, args: &[&str]) -> Result<Value> {
    let output = fixture.command().args(args).output()?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn recent_new_activities_become_one_event_each_and_pages_are_ordered() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let history = HistoryService::new(
        Arc::new(SqliteHistory::open(fixture.settings.database.clone())?),
        100,
    );
    let source = Page(vec![
        activity("10", "2026-12-02T08:00:00.000Z"),
        activity("11", "2026-11-30T18:00:00.000Z"),
        // Older than 48 hours: stored, but not news.
        activity("12", "2026-11-20T08:00:00.000Z"),
    ]);
    history.sync_page(&source, None, 3, 0, || NOW.into())?;
    // A re-sync of the same page, and a later one, record nothing new.
    history.sync_page(&source, None, 3, 0, || NOW.into())?;
    history.sync_page(&source, None, 3, 0, || "2026-12-02T18:00:00.000Z".into())?;
    let events = journal(&fixture).page(0, 100, None)?;
    assert_eq!(
        events
            .iter()
            .map(|e| e.data.garmin_id.as_deref())
            .collect::<Vec<_>>(),
        [Some("10"), Some("11")]
    );
    assert!(events.iter().all(|e| e.state == EventState::Pending));
    assert_eq!(events[1].date.as_deref(), Some("2026-11-30"));
    assert_ne!(events[0].event_id, events[1].event_id);
    assert_eq!(events[0].event_id.len(), 32);

    let http = HttpMcp::start(&fixture, 10)?;
    let first = http.content("get_events_v1", json!({"limit":1}))?;
    assert_eq!(first["more"], true);
    let event = &first["events"][0];
    assert_eq!(event["type"], "activity_created");
    assert_eq!(event["data"], json!({"garmin_id":"10","sport":"running"}));
    assert_eq!(event["date"], "2026-12-02");
    assert_eq!(event["delivery"]["state"], "pending");
    assert!(!first.to_string().contains("Private name"));
    let second = http.content(
        "get_events_v1",
        json!({"after_seq":first["next_after_seq"],"limit":1}),
    )?;
    assert_eq!(second["events"][0]["data"]["garmin_id"], "11");
    let last = http.content(
        "get_events_v1",
        json!({"after_seq":second["next_after_seq"],"limit":1}),
    )?;
    assert_eq!(last["events"], json!([]));
    assert_eq!(last["more"], false);
    assert!(last["next_after_seq"].is_null());
    let invalid = http.call("get_events_v1", json!({"limit":101}))?;
    assert!(invalid["error"].is_object(), "{invalid}");
    http.stop()?;

    let listed = cli(&fixture, &["events", "list", "--after", "1"])?;
    assert_eq!(listed["events"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed["events"][0]["data"]["garmin_id"], "11");
    Ok(())
}

struct Day {
    woke_up: bool,
    weigh_ins: Vec<&'static str>,
}
impl HealthSource for Day {
    fn day(&self, _: Date) -> Result<DayImport, HealthError> {
        let records = |metric: Metric| -> Vec<Record> {
            match metric {
                Metric::Sleep if self.woke_up => vec![Record {
                    observed_at: None,
                    values: BTreeMap::from([(
                        "end_time".into(),
                        Measurement {
                            value: Scalar::Text("2026-12-02T04:30:00.000Z".into()),
                            unit: None,
                        },
                    )]),
                }],
                Metric::Weight => self
                    .weigh_ins
                    .iter()
                    .map(|at| Record {
                        observed_at: Some((*at).into()),
                        values: BTreeMap::from([(
                            "weight".into(),
                            Measurement {
                                value: Scalar::Number(81.4),
                                unit: Some("kg".into()),
                            },
                        )]),
                    })
                    .collect(),
                _ => vec![],
            }
        };
        Ok(DayImport {
            datasets: Metric::ALL.map(|metric| Dataset {
                section: Section {
                    metric,
                    records: records(metric),
                    sample_count: 0,
                    refreshed_at: None,
                },
                samples: vec![],
            }),
        })
    }
}

#[test]
fn waking_up_and_each_weigh_in_are_recorded_once_and_roll_back_with_the_day() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let health = HealthService::new(
        Arc::new(SqliteHealth::open(
            fixture.settings.database.clone(),
            chrono_tz::Asia::Riyadh,
        )?),
        fixture.settings.health.limits(),
    );
    let today: Date = "2026-12-02".parse()?;
    let morning = "2026-12-02T05:00:00.000Z";
    // Before waking up: nothing to report.
    let asleep = Day {
        woke_up: false,
        weigh_ins: vec![],
    };
    health.sync_day(&asleep, today, || morning.into())?;
    assert!(journal(&fixture).page(0, 100, None)?.is_empty());
    let awake = Day {
        woke_up: true,
        weigh_ins: vec!["2026-12-02T04:45:00.000Z"],
    };
    for _ in 0..3 {
        health.sync_day(&awake, today, || morning.into())?;
    }
    let evening = Day {
        woke_up: true,
        weigh_ins: vec!["2026-12-02T04:45:00.000Z", "2026-12-02T16:00:00.000Z"],
    };
    health.sync_day(&evening, today, || NOW.into())?;
    // An old day imported later is history, not news.
    health.sync_day(&evening, "2026-11-01".parse()?, || NOW.into())?;
    let events = journal(&fixture).page(0, 100, None)?;
    let kinds = events
        .iter()
        .map(|e| (e.kind.as_str(), e.data.observed_at.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            ("sleep_synced", None),
            ("weight_recorded", Some("2026-12-02T04:45:00.000Z")),
            ("weight_recorded", Some("2026-12-02T16:00:00.000Z")),
        ]
    );
    let text = serde_json::to_string(&events.iter().map(|e| &e.data).collect::<Vec<_>>())?;
    assert!(!text.contains("81.4"), "{text}");

    // A failed day write leaves neither the day nor its events behind.
    let connection = rusqlite::Connection::open(&fixture.settings.database.path)?;
    connection.execute_batch("CREATE TRIGGER fail_days BEFORE INSERT ON health_days BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;")?;
    assert!(
        health
            .sync_day(&awake, "2026-12-03".parse()?, || "2026-12-03T05:00:00.000Z"
                .into())
            .is_err()
    );
    assert_eq!(journal(&fixture).page(0, 100, None)?.len(), 3);
    Ok(())
}

#[test]
fn credential_episodes_retry_and_prune_follow_their_rules() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let events = journal(&fixture);
    let at = "2026-12-02T06:00:00.000Z";
    let kind = CredentialKind::ConnectSession;
    assert_eq!(events.credential_failed(kind, Some("f1"), at)?, Some(1));
    // Still expired: further failures are the same episode and record nothing.
    assert_eq!(events.credential_failed(kind, Some("f1"), at)?, None);
    events.credential_ok(kind, at)?;
    assert_eq!(events.credential_failed(kind, Some("f2"), at)?, Some(2));
    let state = events.credential(kind)?.context("state")?;
    assert!(state.expired);
    assert_eq!(state.fingerprint.as_deref(), Some("f2"));
    let page = events.page(0, 100, None)?;
    assert_eq!(page.len(), 2);
    assert!(
        page.iter()
            .all(|e| e.data.kind.as_deref() == Some("connect_session") && e.date.is_none())
    );

    // A refused delivery is dead until an operator re-queues it; a delivered one never is.
    let (first, second) = (page[0].seq, page[1].seq);
    events.close(first, EventState::Dead, Some(410), true)?;
    events.delivered(second, 204, at)?;
    let dead = events.get(first)?.context("dead")?;
    assert_eq!(
        (dead.state, dead.attempts, dead.last_status),
        (EventState::Dead, 1, Some(410))
    );
    assert!(events.close(first, EventState::Dead, None, false).is_err());
    let retried = cli(&fixture, &["events", "retry", &first.to_string()])?;
    assert_eq!(retried["state"], "pending");
    let pending = events.get(first)?.context("pending")?;
    assert_eq!((pending.state, pending.attempts), (EventState::Pending, 0));
    assert!(
        !fixture
            .command()
            .args(["events", "retry", &second.to_string()])
            .output()?
            .status
            .success()
    );
    let delivered = cli(&fixture, &["events", "list", "--state", "delivered"])?;
    assert_eq!(delivered["events"][0]["delivery"]["last_status"], 204);

    // Retention: anything older than 30 days goes; a pruned fact may be recorded again.
    assert!(events.record_one(&NewEvent::sleep_synced(
        "2026-10-01",
        "2026-10-01T05:00:00.000Z"
    ))?);
    assert!(!events.record_one(&NewEvent::sleep_synced(
        "2026-10-01",
        "2026-10-01T05:00:00.000Z"
    ))?);
    let later = chrono::DateTime::parse_from_rfc3339("2026-12-02T18:00:00Z")?.to_utc();
    assert_eq!(events.prune(later)?, 1);
    assert!(cli(&fixture, &["events", "prune"])?["removed"].is_u64());
    assert!(!events.exists("sleep_synced:2026-10-01")?);
    assert_eq!(events.page(0, 100, None)?.len(), 2);
    Ok(())
}

#[test]
fn the_journal_migration_keeps_events_and_never_reuses_a_pruned_sequence_number() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let events = journal(&fixture);
    for date in ["2026-11-30", "2026-12-01", "2026-12-02"] {
        events.record_one(&NewEvent::sleep_synced(date, NOW))?;
    }
    // A schema-16 journal: the old type list, the newest event pruned, no settled_on.
    let db = rusqlite::Connection::open(&fixture.settings.database.path)?;
    db.execute_batch(
        "DELETE FROM events WHERE seq = 3;
         CREATE TABLE events_old AS SELECT * FROM events;
         DROP TABLE events;
         ALTER TABLE scheduler_state DROP COLUMN settled_on;
         ALTER TABLE scheduler_state DROP COLUMN fallback_read_on;
         PRAGMA user_version = 16;",
    )?;
    let schema_15 = include_str!("../../migrations/0015_events.sql");
    let events_table = &schema_15[schema_15.find("CREATE TABLE events").context("table")?
        ..schema_15
            .find("CREATE TABLE garmin_credential_state")
            .context("end")?];
    db.execute_batch(events_table)?;
    db.execute_batch(
        "INSERT INTO events SELECT * FROM events_old; DROP TABLE events_old;
         UPDATE sqlite_sequence SET seq = 3 WHERE name = 'events';",
    )?;
    drop(db);
    fixture.init()?;
    let kept = events.page(0, 100, None)?;
    assert_eq!(
        kept.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [1, 2],
        "rows survive the rebuild"
    );
    assert!(events.record_one(&NewEvent::daily_summary_updated("2026-12-01", NOW))?);
    let next = events.page(2, 100, None)?;
    assert_eq!(next.len(), 1);
    assert_eq!(
        next[0].seq, 4,
        "a reader past seq 3 must still see the new event"
    );
    let db = rusqlite::Connection::open(&fixture.settings.database.path)?;
    let indexes: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND tbl_name = 'events'
         AND name IN ('events_pending', 'events_occurred')",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(indexes, 2);
    Ok(())
}
