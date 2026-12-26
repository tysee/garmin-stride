//! tests/cases/swimming.rs covers pool swims end to end over MCP: a read by ID adds the swum
//! intervals, lengths, SWOLF and moving pace, other sports keep their response, and a drafted
//! stroke is validated, written to Garmin and read back.

use crate::{
    common::{Fixture, mcp::HttpMcp},
    garmin::{KEY, Server, configure, configure_connect},
};
use anyhow::{Context, Result};
use garmin_stride::secrets::{Secrets, profile_key_path};
use serde_json::{Value, json};

const SWIM: &str = "/activity-service/activity/600";

/// 600 m in a 25 m pool: 12 intervals of two lengths, each followed by a rest lap.
fn splits() -> Value {
    let length = |seconds: f64| json!({"distance":25.0,"duration":seconds,"totalNumberOfStrokes":14,"swimStroke":"FREESTYLE"});
    let laps: Vec<Value> = (0..12)
        .flat_map(|_| {
            [
                json!({"distance":50.0,"duration":60.0,"movingDuration":60.0,"averageSWOLF":44.0,
                    "totalNumberOfStrokes":28,"swimStroke":"FREESTYLE","lengthDTOs":[length(29.0),length(31.0)]}),
                json!({"distance":0.0,"duration":20.0,"lengthDTOs":[]}),
            ]
        })
        .collect();
    json!({"activityId":600,"lapDTOs":laps})
}

#[test]
fn pool_swim_details_report_moving_pace_swolf_and_every_length() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let page = json!([
        {"activityId":600,"activityName":"Morning laps","activityType":{"typeKey":"lap_swimming"},
         "startTimeGMT":"2026-11-03 07:00:00","duration":960.0,"distance":600.0,"averageHR":130.0},
        {"activityId":500,"activityName":"Walk","activityType":{"typeKey":"walking"},
         "startTimeGMT":"2026-12-01 08:00:00","duration":600,"distance":800.0}
    ]);
    let summary = json!({"activityId":600,"summaryDTO":{"averageHR":131.0,"distance":600.0,"duration":960.0,
        "movingDuration":720.0,"averageSWOLF":44.0,"totalNumberOfStrokes":336,"poolLength":25.0,
        "unitOfPoolLength":{"unitId":1,"unitKey":"meter","factor":100.0}}});
    let get = |path, body: Value| ("GET", path, 200, body.to_string());
    let garmin = Server::start(vec![
        (
            "POST",
            crate::garmin::TOKEN_PATH,
            200,
            crate::garmin::TOKEN.to_owned(),
        ),
        get(
            "/activitylist-service/activities/search/activities?start=0&limit=2",
            page,
        ),
        get(SWIM, summary),
        get("/activity-service/activity/600/hrTimeInZones", json!([])),
        get("/activity-service/activity/600/splits", splits()),
        // A walk reads no splits: the script would fail on any further request.
        get(
            "/activity-service/activity/500",
            json!({"activityId":500,"summaryDTO":{"averageHR":90.0,"averageSWOLF":44.0}}),
        ),
        get("/activity-service/activity/500/hrTimeInZones", json!([])),
    ])?;
    configure(&fixture, &garmin.base)?;
    configure_connect(&fixture, &garmin.base)?;
    Secrets::save_personal_key(&profile_key_path(&fixture.settings.database.path)?, KEY)?;
    let http = HttpMcp::start(&fixture, 10)?;
    let ask = "Import my swim";
    http.content("sync_activities_v1", json!({"limit":2,"user_request":ask}))?;
    let listed = http.content("get_activity_details_v1", json!({"garmin_id":"600"}))?;
    assert_eq!(listed["details"]["heart_rate"]["avg_bpm"], 130.0);
    assert!(listed["details"]["swimming"].is_null(), "{listed}");
    let sync = |id: &str| {
        http.content(
            "sync_activity_details_v1",
            json!({"garmin_id":id,"user_request":ask}),
        )
    };
    let synced = sync("600")?;
    let stored = http.content("get_activity_details_v1", json!({"garmin_id":"600"}))?;
    assert_eq!(synced, stored, "the breakdown survives storage");
    let swim = &stored["details"]["swimming"];
    assert_eq!(swim["pool_length_meters"], 25.0);
    assert_eq!(swim["moving_pace_seconds_per_100m"], 120.0);
    assert_eq!(swim["moving_seconds"], 720.0);
    assert_eq!(swim["rest_seconds"], 240.0);
    assert_eq!(swim["swolf"], 44.0);
    assert_eq!(swim["strokes"], 336);
    let intervals = swim["intervals"].as_array().context("intervals")?;
    assert_eq!(intervals.len(), 12);
    let distance: f64 = intervals
        .iter()
        .filter_map(|i| i["distance_meters"].as_f64())
        .sum();
    assert_eq!(distance, 600.0);
    assert_eq!(
        intervals[11],
        json!({"index":12,"stroke_type":"freestyle","distance_meters":50.0,"moving_seconds":60.0,
            "rest_seconds":20.0,"moving_pace_seconds_per_100m":120.0,"strokes":28,"swolf":44.0,"lengths":[
            {"index":1,"stroke_type":"freestyle","distance_meters":25.0,"moving_seconds":29.0,"rest_seconds":null,
             "moving_pace_seconds_per_100m":116.0,"strokes":14,"swolf":43.0},
            {"index":2,"stroke_type":"freestyle","distance_meters":25.0,"moving_seconds":31.0,"rest_seconds":null,
             "moving_pace_seconds_per_100m":124.0,"strokes":14,"swolf":45.0}]})
    );

    // Another sport keeps exactly its earlier fields, with an empty swim beside them.
    let mut walk = sync("500")?;
    let details = walk["details"].as_object_mut().context("details")?;
    assert_eq!(details.remove("swimming"), Some(Value::Null));
    assert!(details.remove("synced_at").is_some_and(|v| v.is_string()));
    assert_eq!(
        walk,
        json!({"scope":"local_snapshot",
            "activity":{"garmin_id":"500","name":"Walk","sport":"walking","started_at":"2026-12-01T08:00:00.000Z",
                "duration_seconds":600.0,"distance_meters":800.0},
            "details":{"status":"available","heart_rate":{"avg_bpm":90.0,"max_bpm":null},
                "hr_zones_seconds":{"z1":null,"z2":null,"z3":null,"z4":null,"z5":null},"calories_kcal":null,
                "training_effect":{"aerobic":null,"anaerobic":null,"label":null},"training_load":null,
                "workout_id":null,"workout_name":null}})
    );
    garmin.finish()?;
    http.stop()
}

fn candidate(sport: &str, stroke: Option<&str>) -> Value {
    let mut step = json!({"type":"step","kind":"interval","duration":{"type":"distance","meters":50},"target":{"type":"none"}});
    if let Some(stroke) = stroke {
        step["stroke_type"] = json!(stroke);
    }
    json!({"version":1,"name":"Pool","sport":sport,"pool_length_meters":25,
        "segments":[{"sport":sport,"steps":[step]}]})
}

#[test]
fn a_drafted_stroke_is_validated_saved_to_garmin_and_read_back() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let remote = json!({"workoutId":777,"workoutName":"Pool","description":"","sportType":{"sportTypeKey":"swimming"},
        "poolLength":25.0,"poolLengthUnit":{"unitKey":"meter"},
        "workoutSegments":[{"segmentOrder":1,"sportType":{"sportTypeKey":"swimming"},"workoutSteps":[
            {"type":"ExecutableStepDTO","stepOrder":1,"stepType":{"stepTypeKey":"interval"},
             "endCondition":{"conditionTypeKey":"distance"},"endConditionValue":50.0,
             "targetType":{"workoutTargetTypeKey":"no.target"},"equipmentType":{"equipmentTypeId":0},
             "strokeType":{"strokeTypeId":5,"strokeTypeKey":"fly","displayOrder":5}}]}]});
    let garmin = Server::start(vec![
        (
            "POST",
            "/workout-service/workout",
            200,
            json!({"workoutId":777}).to_string(),
        ),
        (
            "GET",
            "/workout-service/workout/777",
            200,
            remote.to_string(),
        ),
    ])?;
    configure_connect(&fixture, &garmin.base)?;
    let http = HttpMcp::start(&fixture, 10)?;
    let create = "create_workout_draft_v1";
    let unknown = http.call(
        create,
        json!({"workout":candidate("swimming", Some("doggy"))}),
    )?;
    let message = unknown.to_string();
    assert!(
        message.contains("doggy") && message.contains("freestyle"),
        "names the value and the accepted ones: {message}"
    );
    let running = http.call(
        create,
        json!({"workout":candidate("running", Some("freestyle"))}),
    )?;
    assert!(
        running["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("only to swimming")),
        "{running}"
    );
    for stroke in ["freestyle", "backstroke", "breaststroke", "drill", "any"] {
        let draft = http.content(
            create,
            json!({"workout":candidate("swimming", Some(stroke))}),
        )?;
        let step = &draft["workout"]["segments"][0]["steps"][0];
        assert_eq!(step["stroke_type"], stroke);
    }
    let plain = http.content(create, json!({"workout":candidate("swimming", None)}))?;
    let step = &plain["workout"]["segments"][0]["steps"][0];
    assert!(step.get("stroke_type").is_none(), "{step}");
    let draft = http.content(
        create,
        json!({"workout":candidate("swimming", Some("butterfly"))}),
    )?;
    assert!(
        draft["review"]
            .as_str()
            .is_some_and(|r| r.contains("Stroke: butterfly"))
    );
    let saved = http.content(
        "save_workout_draft_to_garmin_v1",
        json!({"id":draft["id"],"revision":draft["revision"],"user_request":"Save the butterfly set"}),
    )?;
    assert_eq!(saved["state"], "verified", "{saved}");
    let sent = garmin
        .writes
        .lock()
        .map_err(|_| anyhow::anyhow!("recorded writes"))?
        .clone();
    assert_eq!(
        sent[0]["workoutSegments"][0]["workoutSteps"][0]["strokeType"],
        json!({"strokeTypeId":5,"strokeTypeKey":"fly","displayOrder":5})
    );
    // The saved swim is readable and editable again, with its stroke.
    let read = http.content("get_workout_v1", json!({"id":777}))?;
    assert!(read["read_only_reason"].is_null(), "{read}");
    assert_eq!(
        read["definition"]["segments"][0]["steps"][0]["stroke_type"],
        "butterfly"
    );
    garmin.finish()?;
    http.stop()
}
