//! tests/cases/coach.rs drives Coach import, evidence review, revision-checked updates and the
//! journaled move of one session through a running authenticated MCP server, the CLI and real
//! SQLite. Only external Garmin is scripted.

use crate::{
    common::{Fixture, mcp::HttpMcp},
    garmin::{Server, configure_connect},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};

pub(super) const PLANS: &str = "/trainingplan-service/trainingplan/plans?limit=100&start=1";
pub(super) const WEEK: &str =
    "/workout-service/schedule/workoutScheduleByPeriod?startDate=2026-10-26&endDate=2026-11-01";
pub(super) fn plans() -> String {
    json!({"trainingPlanList":[{"trainingPlanId":42,"name":"Push, Pull, Legs","trainingPlanCategory":"STRENGTH","trainingStatus":{"statusKey":"Scheduled"},"startDate":"2026-10-27T00:00:00.0","endDate":"2026-12-05T00:00:00.0"}]}).to_string()
}
pub(super) fn workout() -> Value {
    json!({"workoutId":777,"trainingPlanId":42,"workoutName":"Push Day","description":null,"sportType":{"sportTypeKey":"strength_training"},"workoutSegments":[{"segmentOrder":1,"sportType":{"sportTypeKey":"strength_training"},"workoutSteps":[{"type":"ExecutableStepDTO","stepOrder":21,"stepType":{"stepTypeKey":"interval"},"endCondition":{"conditionTypeKey":"reps"},"endConditionValue":8.0,"isMinReps":true,"targetType":{"workoutTargetTypeKey":"no.target"},"category":"BENCH_PRESS","exerciseName":"BARBELL_BENCH_PRESS","relativeWeight":"HEAVY","weightValue":null}]}]})
}
pub(super) fn schedule(w: &Value) -> String {
    json!([{"workoutScheduleId":99,"calendarDate":"2026-10-27","workout":w,"associatedActivityId":null}]).to_string()
}
#[test]
fn agent_reads_coach_proposes_reviews_saves_and_delivers_same_plan_workout() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let original = workout();
    let mut updated = original.clone();
    let st = &mut updated["workoutSegments"][0]["workoutSteps"][0];
    st["relativeWeight"] = Value::Null;
    st["weightValue"] = json!(40.0);
    st["weightUnit"] = json!({"unitKey":"kilogram"});
    let g = Server::start(vec![
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, schedule(&original)),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
        ("PUT", "/workout-service/workout/777", 200, "{}".into()),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            updated.to_string(),
        ),
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, schedule(&updated)),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            updated.to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            updated.to_string(),
        ),
        (
            "GET",
            "/device-service/deviceregistration/devices",
            200,
            json!([{"unitId":99,"productDisplayName":"Test watch"}]).to_string(),
        ),
        (
            "POST",
            "/device-service/devicemessage/messages",
            200,
            "[]".into(),
        ),
    ])?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    let dates = json!({"start":"2026-10-26","end":"2026-11-01"});
    assert_eq!(
        http.content("get_coach_v1", dates.clone())?["status"],
        "not_synced"
    );
    let imported = http.content(
        "sync_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01","user_request":"Read my Coach week"}),
    )?;
    assert_eq!(imported["snapshot"]["plans"][0]["id"], 42);
    let source = http.content("get_workout_v1", json!({"id":777}))?;
    let mut candidate = source["definition"].clone();
    assert_eq!(
        candidate["segments"][0]["steps"][0]["duration"]["type"],
        "minimum_repetitions"
    );
    assert_eq!(
        candidate["segments"][0]["steps"][0]["exercise"]["relative_load"],
        "heavy"
    );
    candidate["segments"][0]["steps"][0]["exercise"]["relative_load"] = Value::Null;
    candidate["segments"][0]["steps"][0]["exercise"]["weight_kg"] = json!(40.0);
    let source_arg = json!({"id":777,"revision":source["revision"]});
    assert!(
        !http.call(
            "create_workout_draft_v1",
            json!({"source":source_arg,"workout":candidate})
        )?["error"]
            .is_null()
    );
    let explanation = "User-selected test load of 40 kg; no inferred conversion from heavy. Keep minimum eight repetitions.";
    let draft = http.content(
        "create_workout_draft_v1",
        json!({"source":source_arg,"workout":candidate,"explanation":explanation}),
    )?;
    assert_eq!(draft["source"]["coach_plan_id"], 42);
    let review = http.content("get_workout_draft_v1", json!({"id":draft["id"]}))?;
    let text = review["review"].as_str().context("review text")?;
    for needle in [
        "BEFORE",
        "AFTER",
        "heavy relative load",
        "40 kg",
        "at least 8 reps",
        explanation,
    ] {
        assert!(text.contains(needle), "{text}");
    }
    assert!(
        !http.call(
            "save_workout_draft_to_garmin_v1",
            json!({"id":draft["id"],"revision":2,"user_request":"Save this test"})
        )?["error"]
            .is_null()
    );
    let saved = http.content(
        "save_workout_draft_to_garmin_v1",
        json!({"id":draft["id"],"revision":draft["revision"],"user_request":"Save this test"}),
    )?;
    assert_eq!(saved["state"], "verified");
    assert_eq!(saved["remote_id"], 777);
    assert_eq!(saved["explanation"], explanation);
    let write = g
        .writes
        .lock()
        .map_err(|_| anyhow::anyhow!("write mutex"))?[0]
        .clone();
    assert_eq!(write["trainingPlanId"], 42);
    assert_eq!(
        write["workoutSegments"][0]["workoutSteps"][0]["weightValue"],
        40.0
    );
    assert_eq!(
        write["workoutSegments"][0]["workoutSteps"][0]["isMinReps"],
        true
    );
    let after = http.content(
        "sync_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01","user_request":"Check my saved Coach week"}),
    )?;
    assert_eq!(after["snapshot"]["sessions"][0]["schedule_id"], 99);
    assert_eq!(
        after["snapshot"]["sessions"][0]["workout"]["coach_plan_id"],
        42
    );
    let sent = http.content("send_workout_to_device_v1",
        json!({"id":777,"device_id":99,"user_request":"Send this reviewed Coach workout to my test watch"}))?;
    assert_eq!(sent["queued"], true);
    assert_eq!(sent["watch_receipt"], "unconfirmed");
    let delivery = http.content(
        "get_workout_deliveries_v1",
        json!({"workout_id":777,"device_id":99}),
    )?;
    assert_eq!(delivery["deliveries"][0]["state"], "queued");
    let every_device = http.content("get_workout_deliveries_v1", json!({"workout_id":777}))?;
    assert_eq!(every_device["deliveries"][0]["device_id"], 99);
    let source = http.content("get_workout_v1", json!({"id":777}))?;
    assert_eq!(source["coach_plan_id"], 42);
    let library = http.content("list_workouts_v1", json!({}))?;
    assert_eq!(library["workouts"][0]["id"], 777);
    let standalone = http.content("list_workouts_v1", json!({"standalone":true}))?;
    assert_eq!(standalone["workouts"], json!([]));
    assert_eq!(delivery["deliveries"][0]["revision"], source["revision"]);
    g.finish()?;
    http.stop()
}
#[test]
fn failed_coach_import_keeps_previous_snapshot_and_window_bounds_are_enforced() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let original = workout();
    let mut invalid = original.clone();
    invalid["trainingPlanId"] = json!(43);
    let g = Server::start(vec![
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, schedule(&original)),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, schedule(&original)),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            invalid.to_string(),
        ),
    ])?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    let args = json!({"start":"2026-10-26","end":"2026-11-01","user_request":"Import my week"});
    let before = http.content("sync_coach_v1", args.clone())?;
    assert!(
        !http.call(
            "sync_coach_v1",
            json!({"start":"2026-10-26","end":"2026-11-02","user_request":"Import my week"})
        )?["error"]
            .is_null()
    );
    assert!(!http.call("sync_coach_v1", args)?["error"].is_null());
    assert_eq!(
        http.content(
            "get_coach_v1",
            json!({"start":"2026-10-26","end":"2026-11-01"})
        )?["snapshot"],
        before["snapshot"]
    );
    g.finish()?;
    http.stop()
}

#[test]
fn plan_ending_before_the_window_is_kept_for_a_session_moved_past_its_end() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    // Plan 42 ends on 2026-12-05; its session was moved to 2026-12-08, in the next week.
    let mut moved = workout();
    moved["workoutName"] = json!("Moved Push Day");
    let row = json!([{"workoutScheduleId":101,"calendarDate":"2026-12-08","workout":moved,"associatedActivityId":null}]);
    let g = Server::start(vec![
        ("GET", PLANS, 200, plans()),
        (
            "GET",
            "/workout-service/schedule/workoutScheduleByPeriod?startDate=2026-12-06&endDate=2026-12-12",
            200,
            row.to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            moved.to_string(),
        ),
    ])?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    let imported = http.content(
        "sync_coach_v1",
        json!({"start":"2026-12-06","end":"2026-12-12","user_request":"Import the week of 6 December"}),
    )?;
    assert_eq!(imported["snapshot"]["plans"][0]["id"], 42, "{imported}");
    assert_eq!(imported["snapshot"]["plans"][0]["end"], "2026-12-05");
    assert_eq!(imported["snapshot"]["sessions"][0]["schedule_id"], 101);
    assert_eq!(imported["snapshot"]["sessions"][0]["date"], "2026-12-08");
    assert_eq!(imported["skipped_sessions"], json!([]));
    let stored = http.content(
        "get_coach_v1",
        json!({"start":"2026-12-06","end":"2026-12-12"}),
    )?;
    assert_eq!(stored["snapshot"], imported["snapshot"]);
    g.finish()?;
    http.stop()
}
#[test]
fn session_without_a_returned_plan_is_skipped_and_the_rest_of_the_week_is_kept() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let valid = workout();
    let mut orphan = workout();
    orphan["workoutId"] = json!(778);
    orphan["trainingPlanId"] = json!(43);
    orphan["workoutName"] = json!("Orphan Day");
    let rows = json!([
        {"workoutScheduleId":99,"calendarDate":"2026-10-27","workout":valid,"associatedActivityId":null},
        {"workoutScheduleId":100,"calendarDate":"2026-10-29","workout":orphan,"associatedActivityId":null}
    ]);
    let g = Server::start(vec![
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, rows.to_string()),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            valid.to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/778",
            200,
            orphan.to_string(),
        ),
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, rows.to_string()),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            valid.to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/778",
            200,
            orphan.to_string(),
        ),
    ])?;
    configure_connect(&f, &g.base)?;
    std::fs::write(
        &f.config,
        std::fs::read_to_string(&f.config)?
            .replace("request_interval_ms = 1000", "request_interval_ms = 1"),
    )?;
    let http = HttpMcp::start(&f, 10)?;
    let imported = http.content(
        "sync_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01","user_request":"Import my week"}),
    )?;
    let sessions = imported["snapshot"]["sessions"]
        .as_array()
        .context("sessions")?;
    assert_eq!(sessions.len(), 1, "{imported}");
    assert_eq!(sessions[0]["schedule_id"], 99);
    assert_eq!(imported["snapshot"]["plans"][0]["id"], 42);
    assert_eq!(
        imported["skipped_sessions"],
        json!([{"schedule_id":100,"date":"2026-10-29","workout_id":778,"plan_id":43,"reason":"plan_unavailable"}])
    );
    // The skipped session's definition is not committed to the library either.
    assert!(!http.call("get_workout_v1", json!({"id":778}))?["error"].is_null());
    http.stop()?;
    // The CLI reports the same skipped session.
    let cli = f
        .command()
        .args([
            "coach",
            "sync",
            "--start",
            "2026-10-26",
            "--end",
            "2026-11-01",
        ])
        .output()?;
    anyhow::ensure!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let cli: Value = serde_json::from_slice(&cli.stdout)?;
    assert_eq!(cli["skipped_sessions"], imported["skipped_sessions"]);
    assert_eq!(
        cli["snapshot"]["sessions"].as_array().map(Vec::len),
        Some(1)
    );
    g.finish()
}
#[test]
fn coach_snapshot_and_library_rollback_together_on_storage_failure() -> Result<()> {
    use garmin_stride::workouts::{
        SqliteWorkouts, WorkoutRepository,
        coach::{Repository, document::SnapshotDocument},
    };
    let f = Fixture::new()?;
    f.init()?;
    let original = workout();
    let g = Server::start(vec![
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, schedule(&original)),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
    ])?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    let before = http.content(
        "sync_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01","user_request":"Import my week"}),
    )?;
    let doc: SnapshotDocument = serde_json::from_value(before["snapshot"].clone())?;
    let mut snapshot: garmin_stride::workouts::coach::Snapshot = doc.try_into()?;
    let repo = SqliteWorkouts::open(f.settings.database.clone())?;
    let original_source = repo.get(777)?;
    snapshot.sessions[0].workout.name = "Must roll back".into();
    let db = rusqlite::Connection::open(&f.settings.database.path)?;
    db.execute_batch("CREATE TRIGGER reject_coach BEFORE INSERT ON coach_snapshots BEGIN SELECT RAISE(ABORT,'fixture failure'); END;")?;
    assert!(repo.put_coach(&snapshot).is_err());
    assert_eq!(repo.get(777)?, original_source);
    assert_eq!(
        serde_json::to_value(SnapshotDocument::from(
            repo.get_coach(snapshot.window)?
                .context("snapshot retained")?
        ))?,
        before["snapshot"]
    );
    g.finish()?;
    http.stop()
}

#[test]
fn coach_save_with_lost_plan_link_stays_unverified() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let original = workout();
    let mut detached = original.clone();
    detached["trainingPlanId"] = Value::Null;
    let g = Server::start(vec![
        ("GET", PLANS, 200, plans()),
        ("GET", WEEK, 200, schedule(&original)),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
        ("PUT", "/workout-service/workout/777", 200, "{}".into()),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            detached.to_string(),
        ),
    ])?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    http.content(
        "sync_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01","user_request":"Import my week"}),
    )?;
    let source = http.content("get_workout_v1", json!({"id":777}))?;
    let draft=http.content("create_workout_draft_v1",json!({"source":{"id":777,"revision":source["revision"]},"workout":source["definition"],"explanation":"Test retention of Coach identity without changing exercise content."}))?;
    let result = http.call(
        "save_workout_draft_to_garmin_v1",
        json!({"id":draft["id"],"revision":draft["revision"],"user_request":"Run this test"}),
    )?;
    assert_eq!(result["error"]["data"]["outcome"], "uncertain");
    assert_eq!(
        http.content("get_workout_draft_v1", json!({"id":draft["id"]}))?["state"],
        "saved"
    );
    g.finish()?;
    http.stop()
}

#[test]
fn agent_edits_coach_percentage_workout_with_null_warmup_targets() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let original: Value = serde_json::from_str(include_str!("../fixtures/coach_push_5x5.json"))?;
    let mut updated = original.clone();
    updated["description"] = json!("Reviewed 5x5 session");
    let g = Server::start(vec![
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            original.to_string(),
        ),
        ("PUT", "/workout-service/workout/777", 200, "{}".into()),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            updated.to_string(),
        ),
    ])?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    http.content(
        "refresh_workout_v1",
        json!({"id":777,"user_request":"Read my Coach workout for editing"}),
    )?;
    let source = http.content("get_workout_v1", json!({"id":777}))?;
    assert!(source["read_only_reason"].is_null(), "{source}");
    let definition = source["definition"].clone();
    assert!(definition.is_object());
    let draft = http.content(
        "create_workout_draft_v1",
        json!({
        "source":{"id":777,"revision":source["revision"]},
        "workout":definition,"explanation":"Keep the original 5x5 at 70% and warmup."}),
    )?;
    let mut candidate = definition.clone();
    candidate["description"] = updated["description"].clone();
    let revised = http.content(
        "revise_workout_draft_v1",
        json!({
        "id":draft["id"],"revision":draft["revision"],"workout":candidate,
        "explanation":"Change only the description; preserve all loads and repetitions."}),
    )?;
    assert_eq!(revised["revision"], 2);
    let review = http.content("get_workout_draft_v1", json!({"id":draft["id"]}))?;
    assert_eq!(review["source"]["definition"], definition);
    let saved = http.content(
        "save_workout_draft_to_garmin_v1",
        json!({
        "id":draft["id"],"revision":2,"user_request":"Save this reviewed description"}),
    )?;
    assert_eq!(saved["state"], "verified");
    let after = http.content("get_workout_v1", json!({"id":777}))?;
    assert_eq!(after["definition"], candidate);
    assert_eq!(after["coach_plan_id"], 42);
    let writes = g
        .writes
        .lock()
        .map_err(|_| anyhow::anyhow!("write mutex"))?;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["workoutId"], 777);
    assert_eq!(writes[0]["trainingPlanId"], 42);
    let steps = writes[0]["workoutSegments"][0]["workoutSteps"]
        .as_array()
        .context("steps")?;
    assert_eq!(steps[0]["targetType"]["workoutTargetTypeKey"], "no.target");
    let groups: Vec<_> = steps
        .iter()
        .filter(|s| s["numberOfIterations"] == 5)
        .collect();
    assert_eq!(groups.len(), 2);
    for group in groups {
        let lift = &group["workoutSteps"][0];
        assert_eq!(lift["endConditionValue"], 5);
        assert_eq!(lift["benchmarkPercentage"], 70);
        assert!(lift["weightValue"].is_null());
        assert_eq!(group["workoutSteps"][1]["endConditionValue"], 180.0);
    }
    drop(writes);
    http.stop()?;
    g.finish()?;
    Ok(())
}

// --- rescheduling one session ---

const ENTRY: &str = "/workout-service/schedule/99";
fn entry(date: &str) -> String {
    json!({"workoutScheduleId":99,"calendarDate":date,"createdDate":"2026-10-01T10:00:00.0","ownerId":5,
        "workout":{"workoutId":777,"workoutName":"Push Day","trainingPlanId":42,"estimatedDurationInSecs":3600},
        "associatedActivityId":null})
    .to_string()
}
fn import_week(http: &HttpMcp) -> Result<()> {
    http.content(
        "sync_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01","user_request":"Read my Coach week"}),
    )?;
    Ok(())
}
const WEEK_IMPORT: [(&str, &str, u16); 3] = [
    ("GET", PLANS, 200),
    ("GET", WEEK, 200),
    ("GET", "/workout-service/workout/777", 200),
];
fn week_script(w: &Value) -> Vec<(&'static str, &'static str, u16, String)> {
    let bodies = [plans(), schedule(w), w.to_string()];
    WEEK_IMPORT
        .iter()
        .zip(bodies)
        .map(|((m, p, s), body)| (*m, *p, *s, body))
        .collect()
}
#[test]
fn agent_moves_one_coach_session_and_the_journal_outlives_the_stale_snapshot() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        ("GET", ENTRY, 200, entry("2026-10-27")),
        ("PUT", ENTRY, 200, "{}".into()),
        ("GET", ENTRY, 200, entry("2026-11-02")),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    let week = json!({"start":"2026-10-26","end":"2026-11-01"});
    let request = "Move Push Day from 27 October to Monday 2 November";
    // Nothing imported yet: the move is refused locally and Garmin sees no request.
    let unknown = http.call(
        "reschedule_coach_session_v1",
        json!({"schedule_id":99,"date":"2026-11-02","user_request":request}),
    )?;
    assert!(
        unknown["error"]["message"]
            .as_str()
            .context("error")?
            .contains("imported Coach window"),
        "{unknown}"
    );
    import_week(&http)?;
    let same_date = http.call(
        "reschedule_coach_session_v1",
        json!({"schedule_id":99,"date":"2026-10-27","user_request":request}),
    )?;
    assert!(!same_date["error"].is_null(), "{same_date}");
    let moved = http.content(
        "reschedule_coach_session_v1",
        json!({"schedule_id":99,"date":"2026-11-02","user_request":request}),
    )?["reschedule"]
        .clone();
    assert_eq!(moved["state"], "moved");
    assert_eq!(moved["from"], "2026-10-27");
    assert_eq!(moved["to"], "2026-11-02");
    assert_eq!(moved["workout_id"], 777);
    assert_eq!(moved["mcp_request"], request);
    let writes = g
        .writes
        .lock()
        .map_err(|_| anyhow::anyhow!("write mutex"))?
        .clone();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["calendarDate"], "2026-11-02");
    assert_eq!(writes[0]["workout"], json!({"workoutId":777}));
    assert_eq!(writes[0]["workoutScheduleId"], 99);
    assert_eq!(writes[0]["createdDate"], "2026-10-01T10:00:00.0");
    // The snapshot keeps the old date; the journal row is visible from both affected weeks.
    let old_week = http.content("get_coach_v1", week)?;
    assert_eq!(old_week["snapshot"]["sessions"][0]["date"], "2026-10-27");
    assert_eq!(old_week["reschedules"][0]["state"], "moved");
    assert_eq!(old_week["reschedules"][0]["schedule_id"], 99);
    let new_week = http.content(
        "get_coach_v1",
        json!({"start":"2026-11-02","end":"2026-11-08"}),
    )?;
    assert_eq!(new_week["status"], "not_synced");
    assert_eq!(new_week["reschedules"][0]["to"], "2026-11-02");
    assert!(
        http.content("get_capabilities_v1", json!({}))?["coach_support"]["rescheduling"]
            .as_bool()
            .context("capability")?
    );
    // The CLI reads the same journal and shows it beside the stale snapshot.
    let shown = f
        .command()
        .args([
            "coach",
            "show",
            "--start",
            "2026-10-26",
            "--end",
            "2026-11-01",
        ])
        .output()?;
    anyhow::ensure!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let shown: Value = serde_json::from_slice(&shown.stdout)?;
    assert_eq!(shown["reschedules"][0]["state"], "moved");
    // The first import is a baseline; the applied move is one Stride-origin event (issue #8).
    let events = http.content("get_events_v1", json!({}))?;
    let changes = events["events"].as_array().context("events")?;
    assert_eq!(changes.len(), 1, "{events}");
    assert_eq!(changes[0]["type"], "coach_schedule_changed");
    assert_eq!(
        changes[0]["data"],
        json!({"window_start":"2026-10-27","window_end":"2026-11-02","origin":"stride"})
    );
    g.finish()?;
    http.stop()
}
#[test]
fn garmin_refusal_closes_the_move_and_a_remote_change_is_a_conflict() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        ("GET", ENTRY, 200, entry("2026-10-27")),
        (
            "PUT",
            ENTRY,
            400,
            json!({"message":"plan does not allow"}).to_string(),
        ),
        // Garmin already moved the entry elsewhere: no write may follow.
        ("GET", ENTRY, 200, entry("2026-10-29")),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    import_week(&http)?;
    let args =
        json!({"schedule_id":99,"date":"2026-11-02","user_request":"Move my leg day to Monday"});
    let refused = http.call("reschedule_coach_session_v1", args.clone())?;
    assert_eq!(refused["error"]["data"]["outcome"], "rejected");
    assert_eq!(refused["error"]["data"]["garmin_status"], 400);
    let journal = http.content(
        "get_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01"}),
    )?["reschedules"]
        .clone();
    assert_eq!(journal.as_array().map(Vec::len), Some(1));
    assert_eq!(journal[0]["state"], "not_applied");
    // Nothing is pending, so a second attempt is accepted locally and compared remotely.
    let conflict = http.call("reschedule_coach_session_v1", args)?;
    assert!(
        conflict["error"]["message"]
            .as_str()
            .context("conflict")?
            .contains("no longer matches"),
        "{conflict}"
    );
    let journal = http.content(
        "get_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01"}),
    )?["reschedules"]
        .clone();
    assert_eq!(journal.as_array().map(Vec::len), Some(2));
    assert_eq!(journal[0]["state"], "not_applied");
    // Only the refused PUT reached Garmin; the conflict sent nothing.
    assert_eq!(
        g.writes
            .lock()
            .map_err(|_| anyhow::anyhow!("write mutex"))?
            .len(),
        1
    );
    g.finish()?;
    http.stop()
}
#[test]
fn uncertain_move_stays_pending_until_reconcile_or_cli_clear() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        ("GET", ENTRY, 200, entry("2026-10-27")),
        ("PUT", ENTRY, 503, "".into()),
        ("GET", ENTRY, 200, entry("2026-10-28")),
        ("GET", ENTRY, 200, entry("2026-10-28")),
        ("GET", ENTRY, 200, entry("2026-11-02")),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    import_week(&http)?;
    let request = "Move Push Day to 2 November";
    let uncertain = http.call(
        "reschedule_coach_session_v1",
        json!({"schedule_id":99,"date":"2026-11-02","user_request":request}),
    )?;
    assert_eq!(uncertain["error"]["data"]["outcome"], "uncertain");
    let pending = http.content(
        "get_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01"}),
    )?["reschedules"]
        .clone();
    assert_eq!(pending[0]["state"], "moving");
    // A second move of the same session is refused locally while one is unresolved.
    let blocked = http.call(
        "reschedule_coach_session_v1",
        json!({"schedule_id":99,"date":"2026-11-03","user_request":request}),
    )?;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .context("blocked")?
            .contains("unresolved"),
        "{blocked}"
    );
    // Garmin shows a third date: reconcile keeps the move open for the user.
    let still_open = http.call(
        "reconcile_coach_reschedule_v1",
        json!({"schedule_id":99,"user_request":request}),
    )?;
    assert_eq!(still_open["error"]["data"]["outcome"], "uncertain");
    // The CLI reconcile reads the same third date and leaves the row open as well.
    let cli_open = f
        .command()
        .args(["coach", "reconcile-reschedule", "--schedule-id", "99"])
        .output()?;
    assert!(!cli_open.status.success());
    assert!(
        String::from_utf8_lossy(&cli_open.stderr).contains("unresolved"),
        "{}",
        String::from_utf8_lossy(&cli_open.stderr)
    );
    assert_eq!(
        http.content(
            "get_coach_v1",
            json!({"start":"2026-10-26","end":"2026-11-01"})
        )?["reschedules"][0]["state"],
        "moving"
    );
    // Then the entry appears on the requested date: reconcile settles it as moved.
    let settled = http.content(
        "reconcile_coach_reschedule_v1",
        json!({"schedule_id":99,"user_request":request}),
    )?;
    assert_eq!(settled["reschedule"]["state"], "moved");
    assert!(
        !http.call(
            "reconcile_coach_reschedule_v1",
            json!({"schedule_id":99,"user_request":request})
        )?["error"]
            .is_null()
    );
    // Clearing applies only to an unresolved move and never contacts Garmin.
    let cleared = f
        .command()
        .args(["coach", "clear-reschedule", "--schedule-id", "99"])
        .output()?;
    assert!(!cleared.status.success());
    // The single PUT that Garmin answered with 503 is the only write; nothing was retried.
    assert_eq!(
        g.writes
            .lock()
            .map_err(|_| anyhow::anyhow!("write mutex"))?
            .len(),
        1
    );
    g.finish()?;
    http.stop()
}
#[test]
fn cli_moves_a_session_and_reports_a_missing_entry_without_retrying() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        ("GET", ENTRY, 200, entry("2026-10-27")),
        ("PUT", ENTRY, 200, "{}".into()),
        ("GET", ENTRY, 404, json!({"message":"gone"}).to_string()),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    std::fs::write(
        &f.config,
        std::fs::read_to_string(&f.config)?
            .replace("request_interval_ms = 1000", "request_interval_ms = 1"),
    )?;
    let imported = f
        .command()
        .args([
            "coach",
            "sync",
            "--start",
            "2026-10-26",
            "--end",
            "2026-11-01",
        ])
        .output()?;
    anyhow::ensure!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let moved = f
        .command()
        .args([
            "coach",
            "reschedule",
            "--schedule-id",
            "99",
            "--date",
            "2026-11-02",
        ])
        .output()?;
    anyhow::ensure!(
        moved.status.success(),
        "{}",
        String::from_utf8_lossy(&moved.stderr)
    );
    let moved: Value = serde_json::from_slice(&moved.stdout)?;
    assert_eq!(moved["reschedule"]["state"], "missing");
    assert!(moved["reschedule"]["mcp_request"].is_null());
    let writes = g
        .writes
        .lock()
        .map_err(|_| anyhow::anyhow!("write mutex"))?
        .clone();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["calendarDate"], "2026-11-02");
    g.finish()?;
    Ok(())
}

// --- placing a library workout on a date and removing one session ---

fn entry_of(schedule_id: u64, date: &str) -> String {
    json!({"workoutScheduleId":schedule_id,"calendarDate":date,"createdDate":"2026-11-30T10:00:00.0","ownerId":5,
        "workout":{"workoutId":777,"workoutName":"Push Day","trainingPlanId":42,"estimatedDurationInSecs":3600},
        "associatedActivityId":null})
    .to_string()
}
fn recorded(g: &Server) -> Result<Vec<Value>> {
    Ok(g.writes
        .lock()
        .map_err(|_| anyhow::anyhow!("write mutex"))?
        .clone())
}
fn calendar_writes(http: &HttpMcp, start: &str, end: &str) -> Result<Value> {
    Ok(http.content("get_coach_v1", json!({"start":start,"end":end}))?["calendar_writes"].clone())
}
const PLACE: &str = "/workout-service/schedule/777";
const PLACED: &str = "/workout-service/schedule/1234";
#[test]
fn agent_places_a_library_workout_on_a_date_and_never_retries() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        (
            "POST",
            PLACE,
            200,
            json!({"workoutScheduleId":1234,"calendarDate":"2026-12-08","workout":{"workoutId":777}})
                .to_string(),
        ),
        ("GET", PLACED, 200, entry_of(1234, "2026-12-08")),
        (
            "POST",
            PLACE,
            400,
            json!({"message":"invalid date"}).to_string(),
        ),
        ("POST", PLACE, 503, "".into()),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    let request = "Put Push Day on Tuesday 8 December";
    // Nothing is in the library yet: refused locally, Garmin sees no request.
    let unknown = http.call(
        "schedule_workout_v1",
        json!({"workout_id":777,"date":"2026-12-08","user_request":request}),
    )?;
    assert!(
        unknown["error"]["message"]
            .as_str()
            .context("error")?
            .contains("not in the local library"),
        "{unknown}"
    );
    import_week(&http)?;
    // A schedule ID is not a workout ID; invalid input never reaches Garmin.
    for (args, needle) in [
        (
            json!({"workout_id":99,"date":"2026-12-08","user_request":request}),
            "schedule ID",
        ),
        (
            json!({"workout_id":0,"date":"2026-12-08","user_request":request}),
            "positive",
        ),
        (
            json!({"workout_id":777,"date":"2026-13-08","user_request":request}),
            "YYYY-MM-DD",
        ),
        (
            json!({"workout_id":777,"date":"2026-12-08","user_request":""}),
            "user_request",
        ),
    ] {
        let refused = http.call("schedule_workout_v1", args)?;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .context("message")?
                .contains(needle),
            "{refused}"
        );
    }
    let placed = http.content(
        "schedule_workout_v1",
        json!({"workout_id":777,"date":"2026-12-08","user_request":request}),
    )?["calendar_write"]
        .clone();
    assert_eq!(placed["action"], "schedule");
    assert_eq!(placed["state"], "applied");
    assert_eq!(placed["schedule_id"], 1234);
    assert_eq!(placed["workout_id"], 777);
    assert_eq!(placed["date"], "2026-12-08");
    assert_eq!(placed["mcp_request"], request);
    assert_eq!(recorded(&g)?, vec![json!({"date":"2026-12-08"})]);
    // The week is not synced; the journal row is still visible beside it.
    let next = http.content(
        "get_coach_v1",
        json!({"start":"2026-12-07","end":"2026-12-13"}),
    )?;
    assert_eq!(next["status"], "not_synced");
    assert_eq!(next["calendar_writes"][0]["state"], "applied");
    // A definite refusal closes the row as not applied.
    let refused = http.call(
        "schedule_workout_v1",
        json!({"workout_id":777,"date":"2026-12-09","user_request":request}),
    )?;
    assert_eq!(refused["error"]["data"]["outcome"], "rejected");
    assert_eq!(refused["error"]["data"]["garmin_status"], 400);
    assert_eq!(
        calendar_writes(&http, "2026-12-07", "2026-12-13")?[0]["state"],
        "not_applied"
    );
    // An unknown outcome stays pending, blocks the same placement and is not retried.
    let uncertain = http.call(
        "schedule_workout_v1",
        json!({"workout_id":777,"date":"2026-12-10","user_request":request}),
    )?;
    assert_eq!(uncertain["error"]["data"]["outcome"], "uncertain");
    let journal = calendar_writes(&http, "2026-12-07", "2026-12-13")?;
    assert_eq!(journal[0]["state"], "pending");
    assert!(journal[0]["schedule_id"].is_null());
    let blocked = http.call(
        "schedule_workout_v1",
        json!({"workout_id":777,"date":"2026-12-10","user_request":request}),
    )?;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .context("blocked")?
            .contains("unresolved"),
        "{blocked}"
    );
    assert_eq!(recorded(&g)?.len(), 3);
    g.finish()?;
    http.stop()?;
    // Without Garmin's schedule ID only the user can close it, and Garmin is not contacted.
    let id = journal[0]["id"].as_u64().context("journal id")?.to_string();
    let reconcile = f
        .command()
        .args(["coach", "reconcile-calendar-write", "--id", &id])
        .output()?;
    assert!(!reconcile.status.success());
    assert!(
        String::from_utf8_lossy(&reconcile.stderr).contains("schedule ID for this placement"),
        "{}",
        String::from_utf8_lossy(&reconcile.stderr)
    );
    let cleared = f
        .command()
        .args(["coach", "clear-calendar-write", "--id", &id])
        .output()?;
    anyhow::ensure!(
        cleared.status.success(),
        "{}",
        String::from_utf8_lossy(&cleared.stderr)
    );
    let shown = f
        .command()
        .args([
            "coach",
            "show",
            "--start",
            "2026-12-07",
            "--end",
            "2026-12-13",
        ])
        .output()?;
    let shown: Value = serde_json::from_slice(&shown.stdout)?;
    assert_eq!(shown["calendar_writes"][0]["state"], "not_applied");
    assert_eq!(shown["calendar_writes"].as_array().map(Vec::len), Some(3));
    Ok(())
}
#[test]
fn agent_removes_one_session_and_a_second_removal_finds_it_missing() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        ("GET", ENTRY, 200, entry("2026-10-27")),
        ("DELETE", ENTRY, 204, "".into()),
        ("GET", ENTRY, 404, json!({"message":"gone"}).to_string()),
        // The snapshot still lists the session; Garmin no longer returns it: nothing is sent.
        ("GET", ENTRY, 404, json!({"message":"gone"}).to_string()),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    let request = "Remove Push Day on 27 October from my calendar";
    let unknown = http.call(
        "unschedule_workout_v1",
        json!({"schedule_id":99,"user_request":request}),
    )?;
    assert!(
        unknown["error"]["message"]
            .as_str()
            .context("error")?
            .contains("imported Coach window"),
        "{unknown}"
    );
    import_week(&http)?;
    // A workout ID is not a schedule ID.
    let wrong = http.call(
        "unschedule_workout_v1",
        json!({"schedule_id":777,"user_request":request}),
    )?;
    assert_eq!(wrong["error"]["code"], -32602);
    assert!(
        wrong["error"]["message"]
            .as_str()
            .context("wrong id")?
            .contains("library workout ID"),
        "{wrong}"
    );
    let removed = http.content(
        "unschedule_workout_v1",
        json!({"schedule_id":99,"user_request":request}),
    )?["calendar_write"]
        .clone();
    assert_eq!(removed["action"], "unschedule");
    assert_eq!(removed["state"], "applied");
    assert_eq!(removed["schedule_id"], 99);
    assert_eq!(removed["date"], "2026-10-27");
    assert_eq!(removed["mcp_request"], request);
    assert_eq!(recorded(&g)?, vec![json!({"DELETE": ENTRY})]);
    // The snapshot is not rewritten; the journal is shown beside it.
    let week = http.content(
        "get_coach_v1",
        json!({"start":"2026-10-26","end":"2026-11-01"}),
    )?;
    assert_eq!(week["snapshot"]["sessions"][0]["schedule_id"], 99);
    assert_eq!(week["calendar_writes"][0]["state"], "applied");
    let again = http.content(
        "unschedule_workout_v1",
        json!({"schedule_id":99,"user_request":request}),
    )?["calendar_write"]
        .clone();
    assert_eq!(again["state"], "missing");
    assert_eq!(recorded(&g)?.len(), 1);
    assert!(
        http.content("get_capabilities_v1", json!({}))?["coach_support"]["scheduling"]
            .as_bool()
            .context("capability")?
    );
    g.finish()?;
    http.stop()
}
#[test]
fn removal_refusal_conflict_and_uncertain_outcome_are_never_retried() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        ("GET", ENTRY, 200, entry("2026-10-27")),
        (
            "DELETE",
            ENTRY,
            400,
            json!({"message":"plan does not allow"}).to_string(),
        ),
        // Garmin moved the entry meanwhile: no DELETE may follow.
        ("GET", ENTRY, 200, entry("2026-10-29")),
        // Then an unknown outcome: the entry stays journaled as pending.
        ("GET", ENTRY, 200, entry("2026-10-27")),
        ("DELETE", ENTRY, 503, "".into()),
        // CLI reconcile: the entry is gone, so the removal applied.
        ("GET", ENTRY, 404, json!({"message":"gone"}).to_string()),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    let http = HttpMcp::start(&f, 10)?;
    import_week(&http)?;
    let args = json!({"schedule_id":99,"user_request":"Drop my push day this week"});
    let refused = http.call("unschedule_workout_v1", args.clone())?;
    assert_eq!(refused["error"]["data"]["outcome"], "rejected");
    assert_eq!(
        calendar_writes(&http, "2026-10-26", "2026-11-01")?[0]["state"],
        "not_applied"
    );
    let conflict = http.call("unschedule_workout_v1", args.clone())?;
    assert!(
        conflict["error"]["message"]
            .as_str()
            .context("conflict")?
            .contains("no longer matches"),
        "{conflict}"
    );
    assert_eq!(
        calendar_writes(&http, "2026-10-26", "2026-11-01")?[0]["state"],
        "not_applied"
    );
    let uncertain = http.call("unschedule_workout_v1", args.clone())?;
    assert_eq!(uncertain["error"]["data"]["outcome"], "uncertain");
    let pending = calendar_writes(&http, "2026-10-26", "2026-11-01")?;
    assert_eq!(pending[0]["state"], "pending");
    // While the removal is unresolved, neither a second removal nor a move is sent.
    let blocked = http.call("unschedule_workout_v1", args)?;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .context("blocked")?
            .contains("unresolved removal"),
        "{blocked}"
    );
    let moved = http.call(
        "reschedule_coach_session_v1",
        json!({"schedule_id":99,"date":"2026-11-02","user_request":"Move it instead"}),
    )?;
    assert!(
        moved["error"]["message"]
            .as_str()
            .context("move blocked")?
            .contains("unresolved removal"),
        "{moved}"
    );
    http.stop()?;
    let id = pending[0]["id"].as_u64().context("journal id")?.to_string();
    let settled = f
        .command()
        .args(["coach", "reconcile-calendar-write", "--id", &id])
        .output()?;
    anyhow::ensure!(
        settled.status.success(),
        "{}",
        String::from_utf8_lossy(&settled.stderr)
    );
    let settled: Value = serde_json::from_slice(&settled.stdout)?;
    assert_eq!(settled["calendar_write"]["state"], "applied");
    // Two DELETEs reached Garmin (refused and uncertain); the conflict sent nothing.
    assert_eq!(
        recorded(&g)?,
        vec![json!({"DELETE": ENTRY}), json!({"DELETE": ENTRY})]
    );
    g.finish()
}
#[test]
fn cli_places_and_removes_without_the_mcp_grant_while_mcp_needs_it() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    let mut script = week_script(&workout());
    script.extend([
        (
            "POST",
            PLACE,
            200,
            json!({"workoutScheduleId":1234,"calendarDate":"2026-10-30"}).to_string(),
        ),
        ("GET", PLACED, 200, entry_of(1234, "2026-10-30")),
        ("GET", ENTRY, 200, entry("2026-10-27")),
        ("DELETE", ENTRY, 200, "".into()),
        ("GET", ENTRY, 404, json!({"message":"gone"}).to_string()),
    ]);
    let g = Server::start(script)?;
    configure_connect(&f, &g.base)?;
    std::fs::write(
        &f.config,
        std::fs::read_to_string(&f.config)?
            .replace("request_interval_ms = 1000", "request_interval_ms = 1"),
    )?;
    let run = |args: &[&str]| -> Result<Value> {
        let out = f.command().args(args).output()?;
        anyhow::ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    };
    run(&[
        "coach",
        "sync",
        "--start",
        "2026-10-26",
        "--end",
        "2026-11-01",
    ])?;
    // Without the grant, MCP answers "not enabled" and contacts nothing.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            use rmcp::{ServiceExt, model::CallToolRequestParams, transport::TokioChildProcess};
            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_stride"));
            command
                .arg("--config")
                .arg(&f.config)
                .args(["serve", "--transport", "stdio"])
                .kill_on_drop(true);
            let (transport, _) = TokioChildProcess::builder(command)
                .stderr(std::process::Stdio::null())
                .spawn()?;
            let client = ().serve(transport).await?;
            for (tool, args) in [
                (
                    "schedule_workout_v1",
                    json!({"workout_id":777,"date":"2026-10-30","user_request":"Put it on Friday"}),
                ),
                (
                    "unschedule_workout_v1",
                    json!({"schedule_id":99,"user_request":"Remove Tuesday"}),
                ),
            ] {
                let error = client
                    .call_tool(
                        CallToolRequestParams::new(tool)
                            .with_arguments(args.as_object().context("object")?.clone()),
                    )
                    .await
                    .err()
                    .context("must be denied")?
                    .to_string();
                assert!(error.contains("not enabled"), "{error}");
            }
            client.cancel().await?;
            Ok::<(), anyhow::Error>(())
        })?;
    let placed = run(&[
        "coach",
        "schedule",
        "--workout-id",
        "777",
        "--date",
        "2026-10-30",
    ])?;
    assert_eq!(placed["calendar_write"]["state"], "applied");
    assert_eq!(placed["calendar_write"]["schedule_id"], 1234);
    assert!(placed["calendar_write"]["mcp_request"].is_null());
    let removed = run(&["coach", "unschedule", "--schedule-id", "99"])?;
    assert_eq!(removed["calendar_write"]["state"], "applied");
    let shown = run(&[
        "coach",
        "show",
        "--start",
        "2026-10-26",
        "--end",
        "2026-11-01",
    ])?;
    assert_eq!(shown["calendar_writes"].as_array().map(Vec::len), Some(2));
    assert_eq!(shown["calendar_writes"][0]["action"], "unschedule");
    assert_eq!(shown["calendar_writes"][1]["action"], "schedule");
    assert_eq!(
        recorded(&g)?,
        vec![json!({"date":"2026-10-30"}), json!({"DELETE": ENTRY})]
    );
    g.finish()
}
