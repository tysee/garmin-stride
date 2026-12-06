//! src/garmin/health_tests.rs exercises health boundary validation against public API shapes.
//! Tests distinguish missing observations, reordered descriptors and malformed payloads.

use super::health_decode::decode;
use crate::health::{Limits, Metric, Value};
use anyhow::Result;
use serde_json::json;

fn limits() -> Limits {
    Limits {
        max_days: 31,
        max_samples_per_day: 20,
        max_sample_page: 10,
        max_records_per_metric: 4,
    }
}

#[test]
fn body_battery_columns_are_described_and_missing_samples_remain_null() -> Result<()> {
    let (section, samples) = decode(
        "2026-10-24".parse()?,
        Metric::BodyBattery,
        json!([{
            "date":"2026-10-24","charged":40,"drained":20,
            "bodyBatteryValueDescriptorDTOList":[
                {"bodyBatteryValueDescriptorIndex":2,"bodyBatteryValueDescriptorKey":"timestamp"},
                {"bodyBatteryValueDescriptorIndex":0,"bodyBatteryValueDescriptorKey":"bodyBatteryLevel"}],
            "bodyBatteryValuesArray":[[50,"MEASURED",1792800060000i64],[-1,"UNKNOWN",1792800000000i64]]
        }]),
        limits(),
    )?;
    assert_eq!(section.sample_count, 2);
    assert_eq!(samples[0].value, None);
    assert_eq!(samples[1].value, Some(50.0));
    assert!(samples[0].timestamp.ends_with('Z'));
    Ok(())
}

#[test]
fn weight_converts_garmin_grams_to_kilograms_and_preserves_all_entries() -> Result<()> {
    let (section, _) = decode(
        "2026-10-24".parse()?,
        Metric::Weight,
        json!({"dailyWeightSummaries":[{
        "summaryDate":"2026-10-24","allWeightMetrics":[
            {"calendarDate":"2026-10-24","timestampGMT":"2026-10-24T08:00:00+03:00","weight":75500.0,"bodyFat":18},
            {"calendarDate":"2026-10-24","timestampGMT":"2026-10-24T20:00:00+03:00","weight":76000.0}
        ]}]}),
        limits(),
    )?;
    assert_eq!(section.records.len(), 2);
    assert_eq!(
        section.records[0].values["weight"].value,
        Value::Number(75.5)
    );
    assert_eq!(
        section.records[0].values["weight"].unit.as_deref(),
        Some("kg")
    );
    assert_eq!(
        section.records[0].observed_at.as_deref(),
        Some("2026-10-24T05:00:00.000Z")
    );
    assert_eq!(
        section.records[0].values["body_fat"].value,
        Value::Number(18.0)
    );
    assert_eq!(
        section.records[0].values["body_fat"].unit.as_deref(),
        Some("%")
    );
    assert!(!section.records[1].values.contains_key("body_fat"));
    Ok(())
}

#[test]
fn weight_with_full_body_composition_is_mapped_with_units_and_without_substitutes() -> Result<()> {
    // Key names follow the weight-service format; values are synthetic.
    let (section, _) = decode(
        "2026-10-24".parse()?,
        Metric::Weight,
        json!({"dailyWeightSummaries":[{
        "summaryDate":"2026-10-24","allWeightMetrics":[
            {"calendarDate":"2026-10-24","timestampGMT":1792828800000i64,"weight":80250.0,"bmi":24.6,
             "bodyFat":21.4,"bodyWater":55.1,"boneMass":3400.0,"muscleMass":36200.0,"visceralFat":9,
             "physiqueRating":5,"metabolicAge":33,"sourceType":"INDEX_SCALE"},
            {"calendarDate":"2026-10-24","timestampGMT":1792857600000i64,"weight":80000.0,"bmi":24.5,
             "bodyFat":null,"bodyWater":null,"boneMass":null,"muscleMass":null,"visceralFat":null,
             "physiqueRating":null,"metabolicAge":null,"sourceType":"MANUAL"}
        ]}]}),
        limits(),
    )?;
    let full = &section.records[0].values;
    for (name, value, unit) in [
        ("weight", 80.25, Some("kg")),
        ("bmi", 24.6, Some("kg/m2")),
        ("body_fat", 21.4, Some("%")),
        ("body_water", 55.1, Some("%")),
        ("bone_mass", 3.4, Some("kg")),
        ("muscle_mass", 36.2, Some("kg")),
        ("visceral_fat", 9.0, Some("rating")),
        ("physique_rating", 5.0, Some("rating")),
        ("metabolic_age", 33.0, Some("years")),
    ] {
        assert_eq!(full[name].value, Value::Number(value), "{name}");
        assert_eq!(full[name].unit.as_deref(), unit, "{name}");
    }
    assert_eq!(full["source_type"].value, Value::Text("INDEX_SCALE".into()));
    let manual = &section.records[1].values;
    assert_eq!(
        manual.keys().map(String::as_str).collect::<Vec<_>>(),
        ["bmi", "source_type", "weight"]
    );
    // Out-of-range composition is a malformed response, never a silent gap.
    let bad = decode(
        "2026-10-24".parse()?,
        Metric::Weight,
        json!({"dailyWeightSummaries":[{"summaryDate":"2026-10-24","allWeightMetrics":[
            {"calendarDate":"2026-10-24","weight":80000.0,"bodyFat":140.0}]}]}),
        limits(),
    );
    assert!(bad.is_err());
    Ok(())
}

#[test]
fn malformed_health_never_becomes_no_data() -> Result<()> {
    let date = "2026-10-24".parse()?;
    for (metric, payload) in [
        (Metric::Daily, json!({"error":"unauthorized"})),
        (
            Metric::Sleep,
            json!({"calendarDate":"2026-10-23","sleepTimeSeconds":100}),
        ),
        (
            Metric::Daily,
            json!({"calendarDate":"2026-10-24","totalSteps":"many"}),
        ),
        (
            Metric::TrainingReadiness,
            json!({"calendarDate":"2026-10-24","timestamp":"bad","score":5}),
        ),
        (
            Metric::TrainingReadiness,
            json!({"calendarDate":"2026-10-24","timestamp":"2026-10-24T08:00:00Z","score":101}),
        ),
        (
            Metric::HeartRate,
            json!({"calendarDate":"2026-10-24","heartRateValues":[[1792800000000i64,50]]}),
        ),
        (
            Metric::Hrv,
            json!({"hrvSummary":null,"hrvReadings":[{"hrvValue":30}]}),
        ),
        (
            Metric::Spo2,
            json!({"calendarDate":"2026-10-24","averageSpO2":120}),
        ),
    ] {
        assert!(
            decode(date, metric, payload, limits()).is_err(),
            "{}",
            metric.as_str()
        );
    }
    Ok(())
}

#[test]
fn explicit_empty_datasets_and_bounds_are_distinct() -> Result<()> {
    let date = "2026-10-24".parse()?;
    for metric in Metric::ALL {
        let payload = if metric == Metric::BodyBattery {
            json!([])
        } else {
            json!(null)
        };
        let (section, samples) = decode(date, metric, payload, limits())?;
        assert!(section.records.is_empty() && samples.is_empty());
    }
    let row = json!({"calendarDate":"2026-10-24","timestamp":"2026-10-24T08:00:00Z","score":50});
    assert!(
        decode(
            date,
            Metric::TrainingReadiness,
            json!([row.clone(), row.clone(), row.clone(), row.clone(), row]),
            limits()
        )
        .is_err()
    );
    Ok(())
}
#[test]
fn empty_sleep_dto_is_not_an_undated_observation() -> Result<()> {
    let date = "2026-10-24".parse()?;
    let empty = json!({"id":null,"calendarDate":null,"sleepTimeSeconds":null,
        "sleepStartTimestampGMT":null,"sleepEndTimestampGMT":null,"deviceRemCapable":false,
        "retro":false,"sleepNeed":{"calendarDate":"2026-10-24","actual":480}});
    let (section, samples) = decode(date, Metric::Sleep, empty.clone(), limits())?;
    assert!(section.records.is_empty() && samples.is_empty());
    for (key, value) in [
        ("sleepTimeSeconds", json!(0)),
        ("sleepEndTimestampGMT", json!(1792800000000i64)),
        ("sleepScores", json!({"overall":{"value":70}})),
        ("unknownObservation", json!(1)),
        ("id", json!(123)),
    ] {
        let mut malformed = empty.clone();
        malformed[key] = value;
        assert!(
            decode(date, Metric::Sleep, malformed, limits()).is_err(),
            "{key}"
        );
    }
    assert!(decode(date, Metric::Sleep, json!({"calendarDate":null}), limits()).is_err());
    Ok(())
}
#[test]
fn empty_body_battery_placeholders_do_not_require_invented_columns() -> Result<()> {
    let date = "2026-10-24".parse()?;
    let empty = json!([{"date":"2026-10-24","charged":null,"drained":null,
        "startTimestampGMT":null,"endTimestampGMT":null,"bodyBatteryValueDescriptorDTOList":null,
        "bodyBatteryValuesArray":[[1792800000000i64,null],[1792800060000i64,null]]}]);
    let (section, samples) = decode(date, Metric::BodyBattery, empty.clone(), limits())?;
    assert!(section.records.is_empty() && samples.is_empty());
    for (field, value) in [
        ("charged", json!(40)),
        ("bodyBatteryValuesArray", json!([[1792800000000i64, 50]])),
        ("bodyBatteryValuesArray", json!([["bad time", null]])),
        (
            "bodyBatteryValuesArray",
            json!([[1792800000000i64, null, null]]),
        ),
        ("unknownMeasurement", json!(1)),
    ] {
        let mut bad = empty.clone();
        bad[0][field] = value;
        assert!(
            decode(date, Metric::BodyBattery, bad, limits()).is_err(),
            "{field}"
        );
    }
    let mut bounded = limits();
    bounded.max_samples_per_day = 1;
    assert!(decode(date, Metric::BodyBattery, empty, bounded).is_err());
    Ok(())
}
#[test]
fn empty_sleep_dto_with_planning_blocks_is_no_data() -> Result<()> {
    // Shape Garmin returned for a night without a recorded sleep (values synthetic).
    let date = "2026-11-28".parse()?;
    let need = json!({"calendarDate":"2026-11-28","deviceId":1,"baseline":480,"actual":470,
        "feedback":"NO_CHANGE","displayedForTheDay":true,"recommendedBedtimeStartMins":1320});
    let empty = json!({"id":null,"userProfilePK":null,"calendarDate":null,"sleepTimeSeconds":null,
        "napTimeSeconds":null,"sleepWindowConfirmed":null,"sleepWindowConfirmationType":null,
        "sleepStartTimestampGMT":null,"sleepEndTimestampGMT":null,"sleepStartTimestampLocal":null,
        "sleepEndTimestampLocal":null,"autoSleepStartTimestampGMT":null,
        "autoSleepEndTimestampGMT":null,"sleepQualityTypePK":null,"sleepResultTypePK":null,
        "unmeasurableSleepSeconds":null,"deepSleepSeconds":null,"lightSleepSeconds":null,
        "remSleepSeconds":null,"awakeSleepSeconds":null,"deviceRemCapable":true,"retro":false,
        "sleepNeed":need.clone(),"nextSleepNeed":need,
        "sleepAlignment":{"calendarDate":"2026-11-28","deviceId":1,"status":"ALIGNED",
            "sleepNeedBaselineMins":480,"optimalSleepWindowStartMins":1320,
            "lastSleepMidpointMins":null}});
    let (section, samples) = decode(date, Metric::Sleep, empty.clone(), limits())?;
    assert!(section.records.is_empty() && samples.is_empty());
    for (key, value) in [
        ("nextSleepNeed", json!(480)),
        ("sleepAlignment", json!("ALIGNED")),
        ("deepSleepSeconds", json!(3600)),
    ] {
        let mut malformed = empty.clone();
        malformed[key] = value;
        assert!(
            decode(date, Metric::Sleep, malformed, limits()).is_err(),
            "{key}"
        );
    }
    Ok(())
}
#[test]
fn a_sleep_window_garmin_may_still_change_is_marked_tentative() -> Result<()> {
    let date = "2026-11-28".parse()?;
    let night = json!({"calendarDate":"2026-11-28","sleepTimeSeconds":18000,
        "sleepStartTimestampGMT":1795000000000i64,"sleepEndTimestampGMT":1795018000000i64});
    let confirmation = |fields: serde_json::Value| -> Result<Option<Value>> {
        let mut payload = night.clone();
        if let (Some(target), Some(extra)) = (payload.as_object_mut(), fields.as_object()) {
            target.extend(extra.clone());
        }
        let (section, _) = decode(date, Metric::Sleep, payload, limits())?;
        Ok(section.records[0]
            .values
            .get("confirmation")
            .map(|m| m.value.clone()))
    };
    let text = |s: &str| Some(Value::Text(s.into()));
    for (fields, expected) in [
        (
            json!({"sleepWindowConfirmationType":"ENHANCED_TENTATIVE","sleepWindowConfirmed":false}),
            text("tentative"),
        ),
        (
            json!({"sleepWindowConfirmationType":"auto_tentative"}),
            text("tentative"),
        ),
        (
            json!({"sleepWindowConfirmationType":"UNCONFIRMED"}),
            text("tentative"),
        ),
        (json!({"sleepWindowConfirmed":false}), text("tentative")),
        (
            json!({"sleepWindowConfirmationType":"ENHANCED_CONFIRMED_FINAL","sleepWindowConfirmed":true}),
            text("final"),
        ),
        (
            json!({"sleepWindowConfirmationType":"MANUAL","sleepWindowConfirmed":false}),
            text("final"),
        ),
        (json!({"sleepWindowConfirmed":true}), text("final")),
        // Older devices say neither: the sleep counts as final.
        (json!({}), None),
    ] {
        assert_eq!(confirmation(fields.clone())?, expected, "{fields}");
    }
    Ok(())
}
