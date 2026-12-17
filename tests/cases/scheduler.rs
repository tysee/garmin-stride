//! tests/cases/scheduler.rs covers background sync (issue #9) and the due-workout event
//! (issue #11) through real processes: `stride scheduler tick` against the scripted Garmin
//! stand-in, the credential pause, and `serve --transport http` with and without the double
//! key (`[scheduler] enabled` plus the profile's `background_sync` grant).

use crate::{
    coach::{PLANS, WEEK, plans, schedule, workout},
    common::{Fixture, mcp::HttpMcp},
    garmin::{KEY, Server, TOKEN, TOKEN_PATH, configure, configure_connect},
    health::day_script,
};
use anyhow::{Context, Result, ensure};
use garmin_stride::secrets::{Secrets, profile_key_path};
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    time::{Duration, Instant},
};

type Exchange = (&'static str, &'static str, u16, String);

fn token() -> Exchange {
    ("POST", TOKEN_PATH, 200, TOKEN.to_owned())
}
fn activities(start: &str, end: &str, body: Value) -> Exchange {
    (
        "GET",
        Box::leak(
            format!("/activitylist-service/activities/search/activities?start=0&limit=100&startDate={start}&endDate={end}")
                .into_boxed_str(),
        ),
        200,
        body.to_string(),
    )
}
fn coach_week() -> Vec<Exchange> {
    vec![
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, schedule(&workout())),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            workout().to_string(),
        ),
    ]
}
fn tick(fixture: &Fixture, at: &str) -> Result<Value> {
    let output = fixture
        .command()
        .args(["scheduler", "tick", "--at", at])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
fn events(fixture: &Fixture) -> Result<Vec<Value>> {
    let output = fixture
        .command()
        .args(["events", "list", "--limit", "100"])
        .output()?;
    ensure!(output.status.success());
    let page: Value = serde_json::from_slice(&output.stdout)?;
    Ok(page["events"].as_array().cloned().unwrap_or_default())
}
fn steps(tick: &Value) -> Vec<(String, String)> {
    tick["run"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            (
                s["step"].as_str().unwrap_or_default().to_owned(),
                s["state"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}
fn signed_in(fixture: &Fixture, base: &str) -> Result<()> {
    configure(fixture, base)?;
    configure_connect(fixture, base)?;
    no_jitter(fixture)?;
    Secrets::save_personal_key(&profile_key_path(&fixture.settings.database.path)?, KEY)
}
/// Exact next-tick times: the configured jitter is switched off.
fn no_jitter(fixture: &Fixture) -> Result<()> {
    let mut config = garmin_stride::config::Settings::load(&fixture.config)?;
    config.scheduler.jitter_percent = 0;
    std::fs::write(&fixture.config, toml::to_string(&config)?)?;
    Ok(())
}

#[test]
fn ticks_import_the_day_and_report_a_due_coach_session_once_at_its_check_time() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    // Tuesday 27 October 2026 in Riyadh (UTC+3): a Coach strength session is scheduled.
    let mut script = vec![token(), activities("2026-10-26", "2026-10-27", json!([]))];
    script.push(token());
    script.extend(day_script("2026-10-27"));
    script.extend(coach_week());
    // 21:00, the Tuesday check time: activities and Coach are refreshed first. The morning
    // windows are over without a sleep record, so yesterday is read a final time too, over the
    // same connection.
    script.extend([token(), activities("2026-10-26", "2026-10-27", json!([]))]);
    script.push(token());
    script.extend(day_script("2026-10-27"));
    script.extend(day_script("2026-10-26"));
    script.extend(coach_week());
    // 21:30: checked already, Coach is fresh; only activities and health run.
    script.extend([token(), activities("2026-10-26", "2026-10-27", json!([]))]);
    script.push(token());
    script.extend(day_script("2026-10-27"));
    let garmin = Server::start(script)?;
    signed_in(&fixture, &garmin.base)?;

    let morning = tick(&fixture, "2026-10-27T03:30:00Z")?;
    assert_eq!(
        steps(&morning),
        [
            ("activities".into(), "complete".into()),
            ("strength".into(), "skipped".into()),
            ("health".into(), "complete".into()),
            ("coach".into(), "complete".into()),
        ],
        "{morning}"
    );
    // Inside the 05:30-10:30 window and not yet awake: the next tick is 15 minutes later.
    assert_eq!(morning["mode"], "window");
    assert_eq!(morning["next_tick_at"], "2026-10-27T03:45:00.000Z");
    assert_eq!(morning["due_events"], 0);

    let evening = tick(&fixture, "2026-10-27T18:00:00Z")?;
    assert_eq!(evening["due_events"], 1, "{evening}");
    let again = tick(&fixture, "2026-10-27T18:30:00Z")?;
    assert_eq!(again["due_events"], 0);
    assert!(
        !steps(&again).iter().any(|(step, _)| step == "coach"),
        "{again}"
    );
    garmin.finish()?;

    let due: Vec<_> = events(&fixture)?
        .into_iter()
        .filter(|e| e["type"] == "workout_due_no_activity")
        .collect();
    assert_eq!(due.len(), 1);
    assert_eq!(
        due[0]["data"],
        json!({"schedule_id":99,"date":"2026-10-27","workout_id":777})
    );
    // Background runs are journaled apart and never become a manual run to resume.
    let db = rusqlite::Connection::open(&fixture.settings.database.path)?;
    let triggers: Vec<String> = db
        .prepare("SELECT trigger FROM sync_runs ORDER BY id")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(triggers, ["scheduler", "scheduler", "scheduler"]);
    let resume = fixture.command().args(["sync", "--resume"]).output()?;
    assert!(!resume.status.success());
    let status = fixture.command().args(["scheduler", "status"]).output()?;
    let status: Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(status["last_tick_at"], "2026-10-27T18:30:00.000Z");
    assert!(status["last_error"].is_null());
    Ok(())
}

#[test]
fn an_activity_of_the_same_sport_that_day_raises_no_due_event() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    // A strength activity at 19:10 Riyadh time, listed with its UTC start.
    let done = json!([{"activityId":31,"activityName":"Push","activityType":{"typeKey":"strength_training"},
        "startTimeGMT":"2026-10-27 16:10:00","duration":3000.0,"distance":null}]);
    let mut script = vec![token(), activities("2026-10-26", "2026-10-27", json!([]))];
    script.push(token());
    script.extend(day_script("2026-10-27"));
    script.extend(coach_week());
    script.extend([token(), activities("2026-10-26", "2026-10-27", done)]);
    script.push(token());
    script.extend(day_script("2026-10-27"));
    script.extend(day_script("2026-10-26"));
    script.extend(coach_week());
    let garmin = Server::start(script)?;
    signed_in(&fixture, &garmin.base)?;
    assert_eq!(tick(&fixture, "2026-10-27T03:30:00Z")?["due_events"], 0);
    let evening = tick(&fixture, "2026-10-27T18:10:00Z")?;
    assert_eq!(evening["due_events"], 0, "{evening}");
    garmin.finish()?;
    assert!(
        events(&fixture)?
            .iter()
            .all(|e| e["type"] != "workout_due_no_activity")
    );
    // The check ran for the day and is not repeated.
    let status = fixture.command().args(["scheduler", "status"]).output()?;
    let status: Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(status["last_tick_at"], "2026-10-27T18:10:00.000Z");
    Ok(())
}

#[test]
fn a_refused_key_pauses_its_reads_until_the_key_file_changes() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let garmin = Server::start(vec![
        ("POST", TOKEN_PATH, 401, "{}".into()),
        // After a new key is saved: one more try, which works.
        token(),
        activities("2026-10-26", "2026-10-27", json!([])),
    ])?;
    // No Connect login: only the Personal API key is in play.
    configure(&fixture, &garmin.base)?;
    no_jitter(&fixture)?;
    let key = profile_key_path(&fixture.settings.database.path)?;
    Secrets::save_personal_key(&key, KEY)?;
    let refused = tick(&fixture, "2026-10-27T03:30:00Z")?;
    assert_eq!(refused["credential_refused"], "personal_key", "{refused}");
    // The same key file again: nothing reaches Garmin (the stand-in would see it next).
    let paused = tick(&fixture, "2026-10-27T03:45:00Z")?;
    assert!(
        !steps(&paused).iter().any(|(step, _)| step == "activities"),
        "{paused}"
    );
    // Saving the key again (here the same fixture key) changes the file; that is the signal.
    std::fs::remove_file(&key)?;
    Secrets::save_personal_key(&key, KEY)?;
    let saved = std::fs::read_to_string(&key)?;
    std::fs::write(&key, format!("# saved again\n{saved}"))?;
    let resumed = tick(&fixture, "2026-10-27T04:00:00Z")?;
    assert_eq!(steps(&resumed)[0], ("activities".into(), "complete".into()));
    garmin.finish()?;
    let expired: Vec<_> = events(&fixture)?
        .into_iter()
        .filter(|e| e["type"] == "garmin_session_expired")
        .collect();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0]["data"], json!({"kind":"personal_key"}));
    Ok(())
}

/// Accepts connections without answering; counts how many arrived.
fn silent_garmin() -> Result<(TcpListener, String)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let base = format!("http://{}", listener.local_addr()?);
    Ok((listener, base))
}
fn connections(listener: &TcpListener) -> usize {
    std::iter::from_fn(|| listener.accept().ok()).count()
}
fn set_scheduler(fixture: &Fixture, enabled: bool) -> Result<()> {
    let mut config = garmin_stride::config::Settings::load(&fixture.config)?;
    config.scheduler.enabled = enabled;
    std::fs::write(&fixture.config, toml::to_string(&config)?)?;
    Ok(())
}

#[test]
fn the_server_syncs_in_the_background_only_with_both_keys() -> Result<()> {
    for (enabled, grant) in [(false, true), (true, false), (true, true)] {
        let fixture = Fixture::new()?;
        fixture.init()?;
        let (listener, base) = silent_garmin()?;
        configure(&fixture, &base)?;
        configure_connect(&fixture, &base)?;
        Secrets::save_personal_key(&profile_key_path(&fixture.settings.database.path)?, KEY)?;
        let http = HttpMcp::start_with(&fixture, 10, || {
            set_scheduler(&fixture, enabled)?;
            if grant {
                let output = fixture
                    .command()
                    .args(["users", "allow-background-sync", "owner"])
                    .output()?;
                ensure!(output.status.success());
            }
            Ok(())
        })?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = 0;
        while Instant::now() < deadline && seen == 0 {
            std::thread::sleep(Duration::from_millis(100));
            seen += connections(&listener);
        }
        let capabilities = http.content("get_capabilities_v1", json!({}))?;
        let scheduler = &capabilities["scheduler"];
        if enabled && grant {
            // The first tick starts at once and reaches Garmin.
            assert!(seen > 0, "no background request");
            assert_eq!(scheduler["enabled"], true, "{capabilities}");
        } else {
            assert_eq!(seen, 0, "background request without both keys");
            assert_eq!(scheduler["enabled"], false);
            assert_eq!(scheduler["mode"], "off");
            assert!(scheduler["next_tick_at"].is_null());
        }
        let text = scheduler.to_string();
        assert!(!text.contains(KEY) && !text.contains("garmin.env") && !text.contains('/'));
        // The silent stand-in never answers: stopping must not wait for the tick to finish.
        drop(listener);
        http.stop()?;
    }
    Ok(())
}

#[test]
fn a_registry_from_before_background_sync_asks_for_users_init_and_keeps_its_users() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    crate::common::register_user(&fixture, &fixture, "owner")?;
    // The registry as v0.5.x left it: schema 2, no background_sync column.
    let registry = rusqlite::Connection::open(&fixture.settings.access.registry_path)?;
    registry
        .execute_batch("ALTER TABLE users DROP COLUMN background_sync; PRAGMA user_version = 2;")?;
    drop(registry);
    let list = || fixture.command().args(["users", "list"]).output();
    let before = list()?;
    let stderr = String::from_utf8_lossy(&before.stderr);
    assert!(!before.status.success());
    assert!(
        stderr.contains("schema 2 is older") && stderr.contains("stride users init"),
        "{stderr}"
    );
    for _ in 0..2 {
        // Idempotent: a second run changes nothing.
        let init = fixture.command().args(["users", "init"]).output()?;
        ensure!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
    }
    let after = list()?;
    ensure!(
        after.status.success(),
        "{}",
        String::from_utf8_lossy(&after.stderr)
    );
    let users: Value = serde_json::from_slice(&after.stdout)?;
    let text = users.to_string();
    // The user survives; the new grant stays off until an administrator gives it.
    assert!(text.contains("\"user\":\"owner\""), "{text}");
    assert!(text.contains("\"background_sync\":false"), "{text}");
    Ok(())
}

/// One day's whole-day script with its own step total and, optionally, the night's sleep.
fn day_with(date: &str, steps: u32, sleep_end_ms: Option<i64>) -> Vec<Exchange> {
    day_script(date)
        .into_iter()
        .map(|(method, path, status, body)| {
            let body = if path.starts_with("/usersummary-service/") {
                json!({"calendarDate":date,"totalSteps":steps}).to_string()
            } else if path.starts_with("/sleep-service/")
                && let Some(end) = sleep_end_ms
            {
                json!({"calendarDate":date,"sleepTimeSeconds":25200,
                    "sleepStartTimestampGMT":end - 25_200_000,"sleepEndTimestampGMT":end})
                .to_string()
            } else {
                body
            };
            (method, path, status, body)
        })
        .collect()
}
fn get(path: String, body: Value) -> Exchange {
    (
        "GET",
        Box::leak(path.into_boxed_str()),
        200,
        body.to_string(),
    )
}
/// A Coach import that finds no plans and an empty week.
fn empty_coach(monday: chrono::NaiveDate) -> Vec<Exchange> {
    let sunday = monday + chrono::Duration::days(6);
    vec![
        (
            "GET",
            PLANS,
            200,
            json!({"trainingPlanList":[]}).to_string(),
        ),
        get(
            format!(
                "/workout-service/schedule/workoutScheduleByPeriod?startDate={monday}&endDate={sunday}"
            ),
            json!([]),
        ),
    ]
}
fn daily(fixture: &Fixture, date: &str) -> Result<Value> {
    let output = fixture
        .command()
        .args(["health", "show", "--date", date])
        .output()?;
    ensure!(output.status.success());
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn yesterdays_totals_are_read_again_after_the_sleep_and_today_refreshes_during_the_day()
-> Result<()> {
    use chrono::{Datelike, NaiveDate, SecondsFormat, TimeZone, Utc};
    let fixture = Fixture::new()?;
    fixture.init()?;
    // Real dates in the default zone (Asia/Riyadh, UTC+3): events judge a day by the real
    // time of its import, so a fixed calendar would make yesterday ancient history.
    let zone = chrono_tz::Asia::Riyadh;
    let today = Utc::now().with_timezone(&zone).date_naive();
    let yesterday = today - chrono::Duration::days(1);
    let (t, y, b) = (
        today.to_string(),
        yesterday.to_string(),
        (yesterday - chrono::Duration::days(1)).to_string(),
    );
    let local = |date: NaiveDate, hour: u32, minute: u32| -> Result<String> {
        let at = date
            .and_hms_opt(hour, minute, 0)
            .and_then(|time| zone.from_local_datetime(&time).single())
            .ok_or_else(|| anyhow::anyhow!("local time"))?;
        Ok(at
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Secs, true))
    };
    let monday = |date: NaiveDate| {
        date - chrono::Duration::days(date.weekday().num_days_from_monday().into())
    };
    let woke_at = local(today, 7, 0)?;
    let woke_ms = chrono::DateTime::parse_from_rfc3339(&woke_at)?.timestamp_millis();

    let mut script = vec![token(), activities(&b, &y, json!([]))];
    // Yesterday 06:00: the day so far, before an evening workout.
    script.push(token());
    script.extend(day_with(&y, 1200, None));
    script.extend(empty_coach(monday(yesterday)));
    // Today 07:30: today's import finds the night's sleep, so yesterday is read once more
    // over the same connection and its final total replaces the morning snapshot.
    script.extend([token(), activities(&y, &t, json!([]))]);
    script.push(token());
    script.extend(day_with(&t, 300, Some(woke_ms)));
    script.extend(day_with(&y, 9400, None));
    script.extend(empty_coach(monday(today)));
    // Today 08:30: awake and settled; today's daily summary and weigh-ins only.
    script.extend([token(), activities(&y, &t, json!([]))]);
    script.extend([
        token(),
        get(
            format!("/usersummary-service/usersummary/daily?calendarDate={t}"),
            json!({"calendarDate":t,"totalSteps":2600}),
        ),
        get(
            format!("/weight-service/weight/range/{t}/{t}?includeAll=true"),
            json!({"dailyWeightSummaries":[]}),
        ),
    ]);
    let garmin = Server::start(script)?;
    signed_in(&fixture, &garmin.base)?;

    tick(&fixture, &local(yesterday, 6, 0)?)?;
    let steps_of =
        |date: &str| -> Result<Value> {
            Ok(daily(&fixture, date)?["datasets"]["daily"]["records"][0]["values"]["steps"]["value"]
            .clone())
        };
    assert_eq!(steps_of(&y)?, json!(1200.0));

    let morning = tick(&fixture, &local(today, 7, 30)?)?;
    let health = morning["run"]["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["step"] == "health"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        (&health["state"], &health["saved"]),
        (&json!("complete"), &json!(2)),
        "{morning}"
    );
    assert_eq!(morning["mode"], "day");
    // `health show --date <yesterday>` now has the final total of the finished day.
    assert_eq!(steps_of(&y)?, json!(9400.0));
    assert!(daily(&fixture, &y)?["datasets"]["daily"]["refreshed_at"].is_null());

    let later = tick(&fixture, &local(today, 8, 30)?)?;
    assert_eq!(
        steps(&later).into_iter().find(|(step, _)| step == "health"),
        Some(("health".into(), "complete".into())),
        "{later}"
    );
    garmin.finish()?;
    let day = daily(&fixture, &t)?;
    assert_eq!(steps_of(&t)?, json!(2600.0));
    // The refreshed datasets say so; the rest stays as the morning's whole-day import.
    assert!(
        day["datasets"]["daily"]["refreshed_at"].is_string(),
        "{day}"
    );
    assert!(day["datasets"]["weight"]["refreshed_at"].is_string());
    assert!(day["datasets"]["sleep"]["refreshed_at"].is_null());
    assert_eq!(day["datasets"]["sleep"]["status"], "available");

    let journal = events(&fixture)?;
    let of = |kind: &str| -> Vec<Value> {
        journal
            .iter()
            .filter(|e| e["type"] == kind)
            .map(|e| e["data"].clone())
            .collect()
    };
    assert_eq!(of("sleep_synced"), [json!({"date":t})]);
    // Yesterday's changed totals are news once; today's running totals are not.
    assert_eq!(of("daily_summary_updated"), [json!({"date":y})]);
    Ok(())
}

#[test]
fn a_late_wake_up_still_earns_the_final_read_after_the_morning_fallback() -> Result<()> {
    use chrono::{Datelike, NaiveDate, SecondsFormat, TimeZone, Utc};
    let fixture = Fixture::new()?;
    fixture.init()?;
    let zone = chrono_tz::Asia::Riyadh;
    let today = Utc::now().with_timezone(&zone).date_naive();
    let yesterday = today - chrono::Duration::days(1);
    let (t, y, b) = (
        today.to_string(),
        yesterday.to_string(),
        (yesterday - chrono::Duration::days(1)).to_string(),
    );
    let local = |date: NaiveDate, hour: u32, minute: u32| -> Result<String> {
        let at = date
            .and_hms_opt(hour, minute, 0)
            .and_then(|time| zone.from_local_datetime(&time).single())
            .ok_or_else(|| anyhow::anyhow!("local time"))?;
        Ok(at
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Secs, true))
    };
    let monday = |date: NaiveDate| {
        date - chrono::Duration::days(date.weekday().num_days_from_monday().into())
    };
    let woke_ms = chrono::DateTime::parse_from_rfc3339(&local(today, 11, 15)?)?.timestamp_millis();
    let mut script = vec![token(), activities(&b, &y, json!([]))];
    script.push(token());
    script.extend(day_with(&y, 1200, None));
    script.extend(empty_coach(monday(yesterday)));
    // 10:45, the windows are over and no sleep yet: yesterday is read once as a fallback.
    script.extend([token(), activities(&y, &t, json!([]))]);
    script.push(token());
    script.extend(day_with(&t, 100, None));
    script.extend(day_with(&y, 5000, None));
    script.extend(empty_coach(monday(today)));
    // 11:45, the late sleep arrives: the final read follows in the same tick.
    script.extend([token(), activities(&y, &t, json!([]))]);
    script.push(token());
    script.extend(day_with(&t, 400, Some(woke_ms)));
    script.extend(day_with(&y, 9400, None));
    // 12:30: settled; today's summary only (the Coach week is not due yet).
    script.extend([token(), activities(&y, &t, json!([]))]);
    script.extend([
        token(),
        get(
            format!("/usersummary-service/usersummary/daily?calendarDate={t}"),
            json!({"calendarDate":t,"totalSteps":900}),
        ),
        get(
            format!("/weight-service/weight/range/{t}/{t}?includeAll=true"),
            json!({"dailyWeightSummaries":[]}),
        ),
    ]);
    let garmin = Server::start(script)?;
    signed_in(&fixture, &garmin.base)?;
    for (hour, minute) in [(6, 0), (10, 45), (11, 45), (12, 30)] {
        let date = if hour == 6 { yesterday } else { today };
        let outcome = tick(&fixture, &local(date, hour, minute)?)?;
        assert!(outcome["last_error"].is_null(), "{outcome}");
    }
    garmin.finish()?;
    let final_steps =
        daily(&fixture, &y)?["datasets"]["daily"]["records"][0]["values"]["steps"]["value"].clone();
    assert_eq!(final_steps, json!(9400.0));
    let updates = events(&fixture)?
        .into_iter()
        .filter(|e| e["type"] == "daily_summary_updated")
        .count();
    assert_eq!(
        updates, 2,
        "the fallback and the final read each changed the totals"
    );
    Ok(())
}

/// One day's whole-day script whose night Garmin still calls tentative or already final.
fn day_slept(date: &str, steps: u32, end_ms: i64, confirmation: &str) -> Vec<Exchange> {
    day_with(date, steps, None)
        .into_iter()
        .map(|(method, path, status, body)| {
            let body = if path.starts_with("/sleep-service/") {
                json!({"calendarDate":date,"sleepTimeSeconds":18000,
                    "sleepStartTimestampGMT":end_ms - 18_000_000,"sleepEndTimestampGMT":end_ms,
                    "sleepWindowConfirmed":confirmation.ends_with("FINAL"),
                    "sleepWindowConfirmationType":confirmation})
                .to_string()
            } else {
                body
            };
            (method, path, status, body)
        })
        .collect()
}

/// A partly synced night: the watch uploaded while the user was still asleep, and Garmin
/// returned a tentative sleep window. The morning window keeps its 15-minute ticks until the
/// final sleep arrives; a night that stays tentative counts once the windows are over.
#[test]
fn a_partly_synced_night_keeps_the_morning_window_until_the_sleep_is_final() -> Result<()> {
    use chrono::{Datelike, NaiveDate, SecondsFormat, TimeZone, Utc};
    let zone = chrono_tz::Asia::Riyadh;
    let today = Utc::now().with_timezone(&zone).date_naive();
    let yesterday = today - chrono::Duration::days(1);
    let (t, y) = (today.to_string(), yesterday.to_string());
    let local = |hour: u32, minute: u32| -> Result<String> {
        let at = today
            .and_hms_opt(hour, minute, 0)
            .and_then(|time| zone.from_local_datetime(&time).single())
            .ok_or_else(|| anyhow::anyhow!("local time"))?;
        Ok(at
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Secs, true))
    };
    let ms = |at: &str| -> Result<i64> {
        Ok(chrono::DateTime::parse_from_rfc3339(at)?.timestamp_millis())
    };
    let monday = |date: NaiveDate| {
        date - chrono::Duration::days(date.weekday().num_days_from_monday().into())
    };
    let sleep_synced = |fixture: &Fixture| -> Result<Vec<Value>> {
        Ok(events(fixture)?
            .into_iter()
            .filter(|e| e["type"] == "sleep_synced")
            .map(|e| e["data"].clone())
            .collect())
    };
    // Synced at 06:50 while still asleep; up at 07:40.
    let (partial_end, woke) = (ms(&local(6, 50)?)?, ms(&local(7, 40)?)?);

    // The night becomes final: the tick after waking sees it and ends the window.
    let fixture = Fixture::new()?;
    fixture.init()?;
    let mut script = vec![token(), activities(&y, &t, json!([]))];
    script.push(token());
    script.extend(day_slept(&t, 300, partial_end, "ENHANCED_TENTATIVE"));
    script.extend(empty_coach(monday(today)));
    script.extend([token(), activities(&y, &t, json!([]))]);
    script.push(token());
    script.extend(day_slept(&t, 500, woke, "ENHANCED_CONFIRMED_FINAL"));
    script.extend(day_with(&y, 9400, None));
    let garmin = Server::start(script)?;
    signed_in(&fixture, &garmin.base)?;
    let partial = tick(&fixture, &local(7, 0)?)?;
    assert_eq!(partial["mode"], "window", "{partial}");
    assert_eq!(
        partial["next_tick_at"],
        json!(local(7, 15)?.replace('Z', ".000Z"))
    );
    assert!(sleep_synced(&fixture)?.is_empty());
    let after = tick(&fixture, &local(8, 0)?)?;
    assert_eq!(after["mode"], "day", "{after}");
    assert!(after["last_error"].is_null(), "{after}");
    garmin.finish()?;
    assert_eq!(sleep_synced(&fixture)?, [json!({"date":t})]);
    let sleep = daily(&fixture, &t)?["datasets"]["sleep"]["records"][0]["values"].clone();
    assert_eq!(sleep["confirmation"]["value"], "final", "{sleep}");

    // The night stays tentative: once the windows are over it is the night there is.
    let fixture = Fixture::new()?;
    fixture.init()?;
    let mut script = vec![token(), activities(&y, &t, json!([]))];
    script.push(token());
    script.extend(day_slept(&t, 300, partial_end, "AUTO_TENTATIVE"));
    script.extend(empty_coach(monday(today)));
    script.extend([token(), activities(&y, &t, json!([]))]);
    script.push(token());
    script.extend(day_slept(&t, 2000, partial_end, "AUTO_TENTATIVE"));
    script.extend(day_with(&y, 9400, None));
    script.extend(empty_coach(monday(today)));
    let garmin = Server::start(script)?;
    signed_in(&fixture, &garmin.base)?;
    assert_eq!(tick(&fixture, &local(7, 0)?)?["mode"], "window");
    let late = tick(&fixture, &local(10, 45)?)?;
    assert_eq!(late["mode"], "day", "{late}");
    garmin.finish()?;
    assert_eq!(sleep_synced(&fixture)?, [json!({"date":t})]);
    Ok(())
}

/// Answers every request with HTTP 503 and a body that must never reach a log.
fn failing_garmin(
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(String, std::thread::JoinHandle<()>)> {
    use std::io::{Read, Write};
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let base = format!("http://{}", listener.local_addr()?);
    let worker = std::thread::spawn(move || {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer);
            let body = GARMIN_BODY;
            let _ = write!(
                stream,
                "HTTP/1.1 503 Unavailable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok((base, worker))
}
const GARMIN_BODY: &str = "garmin-response-sentinel resting_hr=48";

#[test]
fn a_failed_tick_is_logged_as_a_warning_with_its_cause_and_streak() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (base, worker) = failing_garmin(stop.clone())?;
    configure(&fixture, &base)?;
    Secrets::save_personal_key(&profile_key_path(&fixture.settings.database.path)?, KEY)?;
    let http = HttpMcp::start_with(&fixture, 10, || {
        set_scheduler(&fixture, true)?;
        let output = fixture
            .command()
            .args(["users", "allow-background-sync", "owner"])
            .output()?;
        ensure!(output.status.success());
        Ok(())
    })?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut scheduler = Value::Null;
    while Instant::now() < deadline && scheduler["last_error"].is_null() {
        std::thread::sleep(Duration::from_millis(200));
        scheduler = http.content("get_capabilities_v1", json!({}))?["scheduler"].clone();
    }
    let logs = http.stop_logs()?;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = worker.join();
    assert_eq!(scheduler["last_error"], "garmin_unavailable", "{scheduler}");

    let text = logs.iter().map(Value::to_string).collect::<String>();
    for secret in [GARMIN_BODY, "resting_hr", KEY, TOKEN] {
        assert!(!text.contains(secret), "{secret} reached the log");
    }
    let calls = crate::common::mcp::lines(&logs, "Garmin call failed");
    let call = calls.first().context("no failed Garmin call logged")?;
    assert_eq!(call["level"], "WARN");
    assert_eq!(call["operation"], format!("POST {TOKEN_PATH}"));
    assert_eq!(call["failure"], "unavailable");
    assert_eq!(call["http_status"], 503);
    assert_eq!(call["attempt"], 1, "writes are never retried");
    assert!(call["duration_ms"].is_u64());
    let ticks = crate::common::mcp::lines(&logs, "background tick finished");
    let tick = ticks.first().context("no tick summary")?;
    assert_eq!(tick["level"], "WARN", "{tick}");
    assert_eq!(tick["user"], "owner");
    assert_eq!(tick["failure"], "unavailable");
    assert_eq!(tick["http_status"], 503);
    assert_eq!(tick["consecutive_failures"], 1);
    assert_eq!(tick["error"], "garmin_unavailable");
    assert!(tick["duration_ms"].is_u64() && tick["activities_saved"] == 0);
    assert!(tick["next_tick_at"].as_str().is_some_and(|t| !t.is_empty()));
    Ok(())
}
