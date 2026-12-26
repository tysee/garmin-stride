//! src/garmin/swimming.rs decodes a pool swim from Connect's activity summary and its
//! `/splits` laps and lengths. Rest laps and idle lengths become the rest of the effort before
//! them, so moving pace never includes time at the wall. Fields Garmin leaves out stay `None`.

use super::activity_details::bounded;
use crate::history::{SwimEffort, SwimInterval, Swimming};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

const MAX_LAPS: usize = 1_000;
const MAX_LENGTHS: usize = 4_000;
const WEEK: f64 = 7.0 * 86_400.0;
/// Garmin rounds times to milliseconds or seconds; smaller differences are not rest.
const TIME_TOLERANCE: f64 = 1.0;

pub(super) fn decode(summary: &Value, splits: &Value) -> Result<Option<Swimming>> {
    let intervals = intervals(splits)?;
    let duration = seconds(summary, "duration")?;
    let reported = seconds(summary, "movingDuration")?.filter(|s| *s > 0.0);
    let swum = sum(intervals.iter().map(|i| i.effort.moving_seconds));
    let rested = intervals
        .iter()
        .filter_map(|i| i.effort.rest_seconds)
        .sum::<f64>()
        > TIME_TOLERANCE;
    // A "moving" time equal to the whole recording cannot be right once laps show rest.
    let counts_rest = matches!((reported, duration), (Some(m), Some(d)) if m + TIME_TOLERANCE >= d);
    let moving = if rested && counts_rest {
        swum
    } else {
        reported.or(swum)
    };
    let swimming = Swimming {
        pool_length_meters: pool_length(summary),
        total: SwimEffort {
            stroke_type: uniform(intervals.iter().map(|i| &i.effort.stroke_type)),
            distance_meters: distance(summary)?
                .or(sum(intervals.iter().map(|i| i.effort.distance_meters))),
            moving_seconds: moving,
            rest_seconds: rest(duration, moving),
            strokes: strokes(summary)?.or(total_strokes(intervals.iter().map(|i| &i.effort))),
            swolf: swolf(summary)?
                .or_else(|| average(intervals.iter().flat_map(|i| &i.lengths).map(|l| l.swolf))),
        },
        intervals,
    };
    Ok((swimming != Swimming::default()).then_some(swimming))
}

fn intervals(splits: &Value) -> Result<Vec<SwimInterval>> {
    let laps = rows(&splits["lapDTOs"], "swim lap list")?;
    ensure!(laps.len() <= MAX_LAPS, "unexpected swim lap count");
    let mut intervals: Vec<SwimInterval> = Vec::new();
    let mut count = 0;
    for lap in laps {
        let raw = rows(&lap["lengthDTOs"], "swim length list")?;
        count += raw.len();
        ensure!(count <= MAX_LENGTHS, "unexpected swim length count");
        let (lengths, idle) = lengths(raw)?;
        let duration = seconds(lap, "duration")?;
        let distance = distance(lap)?;
        if lengths.is_empty() && distance.unwrap_or(0.0) == 0.0 {
            // Rest before the first interval belongs to no interval, only to the activity.
            if let (Some(last), Some(duration)) = (intervals.last_mut(), duration) {
                add(&mut last.effort.rest_seconds, duration);
            }
            continue;
        }
        let swum = sum(lengths.iter().map(|l| l.moving_seconds));
        let reported = seconds(lap, "movingDuration")?.filter(|s| *s > 0.0);
        // Idle lengths can be part of the lap's reported moving time; the swum ones never are.
        let moving = if idle { swum } else { reported.or(swum) };
        intervals.push(SwimInterval {
            effort: SwimEffort {
                stroke_type: stroke(lap)?.or(uniform(lengths.iter().map(|l| &l.stroke_type))),
                distance_meters: distance.or(sum(lengths.iter().map(|l| l.distance_meters))),
                moving_seconds: moving,
                rest_seconds: rest(duration, moving),
                strokes: strokes(lap)?.or(total_strokes(&lengths)),
                swolf: swolf(lap)?.or_else(|| average(lengths.iter().map(|l| l.swolf))),
            },
            lengths,
        });
    }
    Ok(intervals)
}

/// Active lengths, and whether Garmin also recorded idle ones between them.
fn lengths(raw: &[Value]) -> Result<(Vec<SwimEffort>, bool)> {
    let mut lengths: Vec<SwimEffort> = Vec::with_capacity(raw.len());
    let mut idle = false;
    for row in raw {
        let duration = seconds(row, "duration")?;
        let distance = distance(row)?;
        let strokes = strokes(row)?;
        if distance.unwrap_or(0.0) == 0.0 && strokes.unwrap_or(0) == 0 {
            idle = true;
            if let (Some(last), Some(duration)) = (lengths.last_mut(), duration) {
                add(&mut last.rest_seconds, duration);
            }
            continue;
        }
        lengths.push(SwimEffort {
            stroke_type: stroke(row)?,
            distance_meters: distance,
            moving_seconds: duration,
            rest_seconds: None,
            strokes,
            // Garmin defines a length's SWOLF as its seconds plus its strokes.
            swolf: swolf(row)?.or_else(|| {
                let strokes = strokes.filter(|n| *n > 0)?;
                Some((duration? + f64::from(strokes)).round())
            }),
        });
    }
    Ok((lengths, idle))
}

fn rows<'a>(value: &'a Value, what: &'static str) -> Result<&'a [Value]> {
    if value.is_null() {
        return Ok(&[]);
    }
    Ok(value
        .as_array()
        .with_context(|| format!("expected Garmin {what}"))?)
}
fn seconds(value: &Value, field: &str) -> Result<Option<f64>> {
    bounded(value[field].as_f64(), WEEK, "swim time")
}
fn distance(value: &Value) -> Result<Option<f64>> {
    bounded(value["distance"].as_f64(), 1_000_000.0, "swim distance")
}
fn strokes(value: &Value) -> Result<Option<u32>> {
    let count = value["totalNumberOfStrokes"].as_f64();
    Ok(bounded(count, 1_000_000.0, "stroke count")?.map(|n| n.round() as u32))
}
/// Zero is not a possible SWOLF, so Garmin's zero means "not measured".
fn swolf(value: &Value) -> Result<Option<f64>> {
    let reported = value["averageSWOLF"]
        .as_f64()
        .or(value["averageSwolf"].as_f64());
    Ok(bounded(reported, 100_000.0, "SWOLF")?.filter(|n| *n > 0.0))
}
fn stroke(value: &Value) -> Result<Option<String>> {
    let Some(name) = value["swimStroke"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ensure!(
        name.len() <= 40 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "invalid Garmin swim stroke"
    );
    Ok(Some(match name.to_ascii_lowercase().as_str() {
        "free" => "freestyle".into(),
        "back" => "backstroke".into(),
        "breast" => "breaststroke".into(),
        "fly" => "butterfly".into(),
        other => other.into(),
    }))
}
/// The pool length is in the unit named beside it, whose `factor` is its size in centimeters.
/// Without a unit, or when the result is no plausible pool, the length is unknown.
fn pool_length(summary: &Value) -> Option<f64> {
    let meters =
        summary["poolLength"].as_f64()? * summary["unitOfPoolLength"]["factor"].as_f64()? / 100.0;
    (5.0..=150.0).contains(&meters).then_some(meters)
}

fn rest(duration: Option<f64>, moving: Option<f64>) -> Option<f64> {
    Some((duration? - moving?).max(0.0))
}
fn add(total: &mut Option<f64>, value: f64) {
    *total = Some(total.unwrap_or(0.0) + value);
}
/// A sum of known values only: one missing part, or no parts, makes the total unknown.
fn sum(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    values
        .collect::<Option<Vec<_>>>()
        .filter(|v| !v.is_empty())
        .map(|v| v.iter().sum())
}
fn average(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let values = values.collect::<Option<Vec<_>>>()?;
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}
fn total_strokes<'a>(efforts: impl IntoIterator<Item = &'a SwimEffort>) -> Option<u32> {
    sum(efforts.into_iter().map(|e| e.strokes.map(f64::from))).map(|n| n as u32)
}
/// The stroke every part shares, `mixed` when parts differ, unknown when one is missing.
fn uniform<'a>(strokes: impl Iterator<Item = &'a Option<String>>) -> Option<String> {
    let strokes: Vec<&String> = strokes.map(Option::as_ref).collect::<Option<_>>()?;
    let first = *strokes.first()?;
    Some(if strokes.iter().all(|s| *s == first) {
        first.clone()
    } else {
        "mixed".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn length(seconds: f64, strokes: u32) -> Value {
        json!({"distance":25.0,"duration":seconds,"totalNumberOfStrokes":strokes,"swimStroke":"FREESTYLE"})
    }
    /// 100 m freestyle, rest lap, 50 m breaststroke with an idle length: 150 m in a 25 m pool.
    fn fixture() -> (Value, Value) {
        let summary = json!({"distance":150.0,"duration":240.0,"movingDuration":170.0,"averageSWOLF":41.5,
            "totalNumberOfStrokes":78,"poolLength":25.0,"unitOfPoolLength":{"unitKey":"meter","factor":100.0}});
        let mut breast = length(35.0, 11);
        breast["swimStroke"] = json!("BREASTSTROKE");
        let splits = json!({"lapDTOs":[
            {"distance":100.0,"duration":100.0,"movingDuration":100.0,"averageSWOLF":39.0,"swimStroke":"FREESTYLE",
             "totalNumberOfStrokes":56,
             "lengthDTOs":[length(24.0,14),length(25.0,14),length(25.4,14),length(25.6,14)]},
            {"distance":0.0,"duration":40.0,"movingDuration":0.0,"lengthDTOs":[]},
            {"distance":50.0,"duration":100.0,"movingDuration":100.0,"averageSWOLF":46.0,
             "lengthDTOs":[breast, {"distance":0.0,"duration":30.0}, breast]}
        ]});
        (summary, splits)
    }

    #[test]
    fn rest_at_the_wall_never_counts_as_moving_time() -> Result<()> {
        let (summary, splits) = fixture();
        let swim = decode(&summary, &splits)?.context("swim")?;
        assert_eq!(swim.pool_length_meters, Some(25.0));
        assert_eq!(swim.total.moving_seconds, Some(170.0));
        assert_eq!(swim.total.rest_seconds, Some(70.0));
        assert_eq!(swim.total.swolf, Some(41.5));
        assert_eq!(swim.total.stroke_type.as_deref(), Some("mixed"));
        let pace = swim.total.pace_seconds_per_100m().context("pace")?;
        assert!((pace - 113.333).abs() < 0.001 && pace < 240.0 * 100.0 / 150.0);
        let [first, second] = swim.intervals.as_slice() else {
            panic!("the rest lap is not an interval")
        };
        assert_eq!(first.effort.pace_seconds_per_100m(), Some(100.0));
        assert_eq!(first.effort.rest_seconds, Some(40.0));
        assert_eq!(first.effort.strokes, Some(56));
        assert_eq!(first.lengths[0].swolf, Some(38.0));
        assert_eq!(first.lengths[0].pace_seconds_per_100m(), Some(96.0));
        assert_eq!(second.effort.stroke_type.as_deref(), Some("breaststroke"));
        assert_eq!(second.effort.moving_seconds, Some(70.0));
        assert_eq!(second.effort.rest_seconds, Some(30.0));
        assert_eq!(second.effort.strokes, Some(22));
        assert_eq!(second.lengths.len(), 2);
        assert_eq!(second.lengths[0].rest_seconds, Some(30.0));
        assert_eq!(
            sum(swim.intervals.iter().map(|i| i.effort.distance_meters)),
            swim.total.distance_meters
        );
        Ok(())
    }

    #[test]
    fn a_moving_time_that_still_contains_rest_is_replaced_by_the_swum_time() -> Result<()> {
        let (mut summary, splits) = fixture();
        summary["movingDuration"] = json!(240.0);
        let swim = decode(&summary, &splits)?.context("swim")?;
        assert_eq!(swim.total.moving_seconds, Some(170.0));
        summary["movingDuration"] = Value::Null;
        let swim = decode(&summary, &splits)?.context("swim")?;
        assert_eq!(swim.total.moving_seconds, Some(170.0));
        Ok(())
    }

    #[test]
    fn unreported_values_stay_unknown_and_never_become_zero() -> Result<()> {
        assert_eq!(decode(&json!({}), &json!({}))?, None);
        let splits = json!({"lapDTOs":[{"distance":50.0,"duration":60.0,"averageSWOLF":0.0,"lengthDTOs":[
            {"distance":25.0,"duration":30.0,"totalNumberOfStrokes":0,"swimStroke":"DRILL"},
            {"distance":25.0,"totalNumberOfStrokes":-1.0}]}]});
        let swim = decode(&json!({"poolLength":25.0}), &splits)?.context("swim")?;
        assert_eq!(swim.pool_length_meters, None, "no unit, no length");
        let effort = &swim.intervals[0].effort;
        assert_eq!(effort.moving_seconds, None);
        assert_eq!(effort.pace_seconds_per_100m(), None);
        assert_eq!((effort.rest_seconds, effort.swolf), (None, None));
        assert_eq!(effort.stroke_type, None);
        let [drill, unmeasured] = swim.intervals[0].lengths.as_slice() else {
            panic!("both lengths have a distance")
        };
        assert_eq!((drill.strokes, drill.swolf), (Some(0), None));
        assert_eq!((unmeasured.strokes, unmeasured.swolf), (None, None));
        assert_eq!(swim.total.swolf, None);
        assert!(decode(&json!({}), &json!({"lapDTOs":[{"duration":-5.0}]})).is_err());
        assert!(decode(&json!({}), &json!({"lapDTOs":"none"})).is_err());
        Ok(())
    }

    #[test]
    fn pool_length_follows_its_own_unit() {
        let pool = |length: f64, factor: f64| {
            pool_length(&json!({"poolLength":length,"unitOfPoolLength":{"factor":factor}}))
        };
        assert_eq!(pool(25.0, 100.0), Some(25.0));
        assert_eq!(pool(2500.0, 1.0), Some(25.0));
        assert!(pool(25.0, 91.44).is_some_and(|m| (m - 22.86).abs() < 1e-9));
        assert_eq!(pool(2500.0, 100.0), None);
    }
}
