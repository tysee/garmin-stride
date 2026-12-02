//! tests/cases/details.rs covers per-activity details (issue #4) and the byte-exact names Garmin
//! sends (issue #6): list imports store details with no extra request, a per-ID read fills the
//! zones, MCP reports not_synced/no_data/available honestly, and set timing survives storage.

use crate::{
    benchmarks::SETS,
    common::{Fixture, mcp::HttpMcp},
    garmin::{KEY, Server, TOKEN, TOKEN_PATH, configure, configure_connect},
};
use anyhow::Result;
use garmin_stride::{
    history::{
        Activity, ActivityPageSource, ActivityPeriod, HistoryError, HistoryService, SqliteHistory,
    },
    secrets::{Secrets, profile_key_path},
    workouts::benchmarks::{BenchmarkService, SqliteBenchmarks, document::ActivitySetsDocument},
};
use serde_json::json;
use std::sync::Arc;

fn page() -> String {
    json!([
        {"activityId":900000000001u64,"activityName":"Круговая Б — блок","activityType":{"typeKey":"strength_training"},
         "startTimeGMT":"2026-12-02 16:39:24","duration":2049.77,"distance":null,
         "averageHR":104.0,"maxHR":148.0,"calories":287.0,"aerobicTrainingEffect":2.1,
         "anaerobicTrainingEffect":0.8,"trainingEffectLabel":"AEROBIC_BASE","activityTrainingLoad":41.5,
         "hrTimeInZone_1":610.2,"hrTimeInZone_2":900.0,"hrTimeInZone_3":300.0,"hrTimeInZone_4":0.0,
         "hrTimeInZone_5":0.0,"workoutId":1477},
        {"activityId":500,"activityName":"Walk","activityType":{"typeKey":"walking"},
         "startTimeGMT":"2026-12-01 08:00:00","duration":600,"distance":800.0}
    ])
    .to_string()
}

fn history(fixture: &Fixture) -> Result<HistoryService> {
    Ok(HistoryService::new(
        Arc::new(SqliteHistory::open(fixture.settings.database.clone())?),
        100,
    ))
}

#[test]
fn list_import_stores_details_and_mcp_reports_each_status() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let token = || ("POST", TOKEN_PATH, 200, TOKEN.to_owned());
    let activity =
        json!({"activityId":500,"summaryDTO":{"averageHR":90.0},"workoutId":null}).to_string();
    let zones = json!([{"zoneNumber":1,"secsInZone":400.0,"zoneLowBoundary":90}]).to_string();
    let garmin = Server::start(vec![
        token(),
        (
            "GET",
            "/activitylist-service/activities/search/activities?start=0&limit=2",
            200,
            page(),
        ),
        ("GET", "/activity-service/activity/500", 200, activity),
        (
            "GET",
            "/activity-service/activity/500/hrTimeInZones",
            200,
            zones,
        ),
    ])?;
    configure(&fixture, &garmin.base)?;
    configure_connect(&fixture, &garmin.base)?;
    Secrets::save_personal_key(&profile_key_path(&fixture.settings.database.path)?, KEY)?;
    // A library workout with the full name Garmin's watch truncated.
    let db = rusqlite::Connection::open(&fixture.settings.database.path)?;
    db.execute(
        "INSERT INTO workout_library VALUES (1477, 'Круговая Б — блок 1', 'strength_training', 'r1', '2026-12-01T00:00:00Z', '{}')",
        [],
    )?;
    drop(db);
    let http = HttpMcp::start(&fixture, 10)?;
    let ask = "Import my activities";
    assert_eq!(
        http.content("sync_activities_v1", json!({"limit":2,"user_request":ask}))?["received"],
        2
    );
    let strength = http.content(
        "get_activity_details_v1",
        json!({"garmin_id":"900000000001"}),
    )?;
    let details = &strength["details"];
    assert_eq!(details["status"], "available", "{strength}");
    assert_eq!(details["heart_rate"]["avg_bpm"], 104.0);
    assert_eq!(details["hr_zones_seconds"]["z1"], 610.2);
    assert_eq!(details["hr_zones_seconds"]["z5"], 0.0);
    assert_eq!(details["training_effect"]["label"], "AEROBIC_BASE");
    assert_eq!(details["training_load"], 41.5);
    assert_eq!(details["workout_id"], 1477);
    assert_eq!(details["workout_name"], "Круговая Б — блок 1");
    // Garmin's truncated name is stored byte for byte; the summary contract is unchanged.
    let summary = http.content("get_activity_v1", json!({"garmin_id":"900000000001"}))?;
    assert_eq!(summary["activity"]["name"], "Круговая Б — блок");
    assert_eq!(
        summary["activity"]
            .as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>()),
        Some(
            [
                "distance_meters",
                "duration_seconds",
                "garmin_id",
                "name",
                "sport",
                "started_at"
            ]
            .map(String::from)
            .to_vec()
        )
    );
    let walk = http.content("get_activity_details_v1", json!({"garmin_id":"500"}))?;
    assert_eq!(walk["details"]["status"], "no_data", "{walk}");
    assert!(walk["details"]["heart_rate"]["avg_bpm"].is_null());
    assert!(walk["details"]["calories_kcal"].is_null());
    // The per-ID read fills what the list lacked and keeps everything else null.
    let synced = http.content(
        "sync_activity_details_v1",
        json!({"garmin_id":"500","user_request":"Read the walk details"}),
    )?;
    assert_eq!(synced["details"]["status"], "available");
    assert_eq!(synced["details"]["heart_rate"]["avg_bpm"], 90.0);
    assert_eq!(synced["details"]["hr_zones_seconds"]["z1"], 400.0);
    assert!(synced["details"]["hr_zones_seconds"]["z2"].is_null());
    assert!(synced["details"]["workout_id"].is_null());
    assert!(
        http.content("get_activity_details_v1", json!({"garmin_id":"404"}))?["activity"].is_null()
    );
    let unknown = http.call(
        "sync_activity_details_v1",
        json!({"garmin_id":"404","user_request":"Read it"}),
    )?;
    assert!(unknown["error"].is_object(), "{unknown}");
    garmin.finish()?;
    http.stop()
}

#[test]
fn stored_activities_without_details_are_not_synced_and_names_stay_byte_exact() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    fixture.seed()?;
    let history = history(&fixture)?;
    let view = history
        .details("fixture-1")?
        .ok_or_else(|| anyhow::anyhow!("seeded"))?;
    assert!(view.details.is_none());
    assert!(history.details("absent")?.is_none());
    // Exactly 32 UTF-8 bytes, cut by the watch mid-word: Stride must not touch it.
    struct Source;
    impl ActivityPageSource for Source {
        fn page(
            &self,
            _: Option<ActivityPeriod>,
            _: usize,
            _: usize,
        ) -> Result<Vec<Activity>, HistoryError> {
            Ok(vec![Activity {
                garmin_id: "7".into(),
                name: "Круговая Б — блок".into(),
                sport: "strength_training".into(),
                started_at: "2026-12-02T16:39:24.000Z".into(),
                duration_seconds: 1.0,
                distance_meters: None,
                details: None,
            }])
        }
    }
    history.sync_page(&Source, None, 1, 0, || "2026-12-02T17:00:00.000Z".into())?;
    let stored = history
        .find("7")?
        .ok_or_else(|| anyhow::anyhow!("stored"))?;
    assert_eq!(stored.name.as_bytes(), "Круговая Б — блок".as_bytes());
    assert_eq!(stored.name.len(), 32);
    Ok(())
}

#[test]
fn imported_sets_carry_start_and_duration_and_old_rows_report_timing_not_synced() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    fixture.seed()?;
    let db = rusqlite::Connection::open(&fixture.settings.database.path)?;
    db.execute(
        "INSERT INTO activities VALUES ('501','Rows','strength_training','2026-10-23T10:00:00.000Z',600.0,NULL)",
        [],
    )?;
    // A session stored by an earlier version: no timing fields at all.
    db.execute(
        "INSERT INTO strength_sessions VALUES (501,'2026-10-23',?1)",
        [json!({"activity_id":501,"date":"2026-10-23","started_at":"2026-10-23T10:00:00.000Z","synced_at":"2026-10-24T00:00:00Z",
            "sets":[{"position":0,"active":true,"exercise":null,"weight_kg":null,"repetitions":5}]}).to_string()],
    )?;
    drop(db);
    let service = BenchmarkService::new(Arc::new(SqliteBenchmarks::attach(
        fixture.settings.database.clone(),
    )));
    let old = serde_json::to_value(ActivitySetsDocument::from(
        service.activity_sets(501, "2026-10-23".parse()?)?,
    ))?;
    assert_eq!(old["timing"], "not_synced", "{old}");
    assert!(old["session"]["sets"][0]["started_at"].is_null());
    let sets = json!({"activityId":501,"exerciseSets":[
        {"setType":"ACTIVE","exercises":[{"category":"ROW","name":"BARBELL_ROW"}],"weight":40000,"repetitionCount":8,
         "startTime":"2026-10-23T10:00:05.0","duration":42.5},
        {"setType":"REST","exercises":[],"weight":-1,"repetitionCount":null,"startTime":"2026-10-23T10:00:47.5","duration":90.0},
        {"setType":"ACTIVE","exercises":[{"category":"ROW","name":"BARBELL_ROW"}],"weight":40000,"repetitionCount":8,
         "startTime":"2026-10-23T10:02:17.5","duration":null}]});
    let garmin = Server::start(vec![("GET", SETS, 200, sets.to_string())])?;
    configure_connect(&fixture, &garmin.base)?;
    let new = fixture
        .command()
        .args(["benchmark", "sync-activity", "--id", "501"])
        .output()?;
    assert!(
        new.status.success(),
        "{}",
        String::from_utf8_lossy(&new.stderr)
    );
    let new: serde_json::Value = serde_json::from_slice(&new.stdout)?;
    let sets = &new;
    assert_eq!(sets["timing"], "available", "{new}");
    let rows = &sets["session"]["sets"];
    assert_eq!(rows[0]["started_at"], "2026-10-23T10:00:05.000Z");
    assert_eq!(rows[0]["duration_seconds"], 42.5);
    assert_eq!(rows[1]["active"], false);
    assert_eq!(rows[1]["duration_seconds"], 90.0);
    assert!(rows[2]["duration_seconds"].is_null());
    // Work and rest recorded so far stay within the activity (600 s); tolerance: none needed here.
    let total: f64 = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["duration_seconds"].as_f64())
        .sum();
    assert!(total <= 600.0);
    garmin.finish()
}

#[test]
fn migration_from_v13_keeps_rows_and_is_idempotent() -> Result<()> {
    let fixture = Fixture::new()?;
    let path = &fixture.settings.database.path;
    std::fs::create_dir_all(path.parent().ok_or_else(|| anyhow::anyhow!("parent"))?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path.parent().ok_or_else(|| anyhow::anyhow!("parent"))?,
            std::fs::Permissions::from_mode(0o700),
        )?;
    }
    let db = rusqlite::Connection::open(path)?;
    // The v0.5.0 schema, exactly as its migrations built it.
    for sql in [
        include_str!("../../migrations/0001_history.sql"),
        include_str!("../../migrations/0002_sync_state.sql"),
        include_str!("../../migrations/0003_workout_attempts.sql"),
        include_str!("../../migrations/0004_health.sql"),
        include_str!("../../migrations/0005_workout_library.sql"),
        include_str!("../../migrations/0006_benchmarks.sql"),
        include_str!("../../migrations/0007_mcp_requests.sql"),
        include_str!("../../migrations/0008_activity_search.sql"),
        include_str!("../../migrations/0009_coach.sql"),
        include_str!("../../migrations/0010_standalone_workouts.sql"),
        include_str!("../../migrations/0011_sync_runs.sql"),
        include_str!("../../migrations/0012_coach_reschedules.sql"),
        include_str!("../../migrations/0013_coach_calendar_writes.sql"),
    ] {
        db.execute_batch(sql)?;
    }
    db.pragma_update(None, "user_version", 13)?;
    db.execute(
        "INSERT INTO sync_runs VALUES (1,'2026-10-01','2026-10-02','2026-10-02T00:00:00Z',NULL,'partial')",
        [],
    )?;
    drop(db);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    fixture.seed()?;
    fixture.init()?;
    fixture.init()?;
    let history = history(&fixture)?;
    assert_eq!(history.summary()?.activity_count, 2);
    assert!(
        history
            .details("fixture-2")?
            .is_some_and(|v| v.details.is_none())
    );
    Ok(())
}
