//! src/garmin/activity_details.rs validates per-activity physiology: the optional fields of a
//! Personal API activity-list row and, by ID, Connect's activity summary and heart-rate zone
//! times; a pool swim also reads its laps and lengths (`swimming.rs`). Values Garmin leaves
//! out stay `None`; out-of-range values reject the response.
//! Field names follow Garmin Connect's activity format; `stride garmin sample` prints the
//! live key tree (no values) to confirm them against a real account.

use super::ConnectApi;
use crate::history::{ActivityDetails, ActivityDetailsSource, HistoryError, POOL_SWIM_SPORT};
use anyhow::{Context, Result, ensure};
use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

/// Optional physiology carried by one activity-list row; no extra request is needed.
#[derive(Default, Deserialize)]
pub(super) struct ListDetails {
    #[serde(rename = "averageHR")]
    average_hr: Option<f64>,
    #[serde(rename = "maxHR")]
    max_hr: Option<f64>,
    calories: Option<f64>,
    #[serde(rename = "aerobicTrainingEffect")]
    aerobic: Option<f64>,
    #[serde(rename = "anaerobicTrainingEffect")]
    anaerobic: Option<f64>,
    #[serde(rename = "trainingEffectLabel")]
    label: Option<String>,
    #[serde(rename = "activityTrainingLoad")]
    load: Option<f64>,
    #[serde(rename = "hrTimeInZone_1")]
    zone1: Option<f64>,
    #[serde(rename = "hrTimeInZone_2")]
    zone2: Option<f64>,
    #[serde(rename = "hrTimeInZone_3")]
    zone3: Option<f64>,
    #[serde(rename = "hrTimeInZone_4")]
    zone4: Option<f64>,
    #[serde(rename = "hrTimeInZone_5")]
    zone5: Option<f64>,
    #[serde(rename = "workoutId")]
    workout_id: Option<i64>,
}

impl ListDetails {
    pub(super) fn validate(self) -> Result<ActivityDetails> {
        Ok(ActivityDetails {
            avg_hr_bpm: heart_rate(self.average_hr)?,
            max_hr_bpm: heart_rate(self.max_hr)?,
            hr_zones_seconds: [
                zone(self.zone1)?,
                zone(self.zone2)?,
                zone(self.zone3)?,
                zone(self.zone4)?,
                zone(self.zone5)?,
            ],
            calories_kcal: bounded(self.calories, 100_000.0, "calories")?,
            aerobic_training_effect: bounded(self.aerobic, 5.0, "Training Effect")?,
            anaerobic_training_effect: bounded(self.anaerobic, 5.0, "Training Effect")?,
            training_effect_label: label(self.label)?,
            training_load: bounded(self.load, 10_000.0, "training load")?,
            workout_id: workout(self.workout_id)?,
            swimming: None,
        })
    }
}

/// Garmin marks unmeasured readings with -1/-2; they are absent, never negative values.
fn present(value: Option<f64>) -> Option<f64> {
    value.filter(|v| *v != -1.0 && *v != -2.0)
}
pub(super) fn bounded(value: Option<f64>, max: f64, what: &str) -> Result<Option<f64>> {
    let Some(value) = present(value) else {
        return Ok(None);
    };
    ensure!(
        value.is_finite() && (0.0..=max).contains(&value),
        "Garmin activity {what} is outside its supported range"
    );
    Ok(Some(value))
}
fn heart_rate(value: Option<f64>) -> Result<Option<f64>> {
    bounded(value, 350.0, "heart rate")
}
/// Seconds in one zone; one activity never exceeds a week.
fn zone(value: Option<f64>) -> Result<Option<f64>> {
    bounded(value, 7.0 * 86_400.0, "heart-rate zone time")
}
fn label(value: Option<String>) -> Result<Option<String>> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    ensure!(
        value.len() <= 100 && !value.chars().any(char::is_control),
        "invalid Garmin Training Effect label"
    );
    Ok(Some(value))
}
fn workout(value: Option<i64>) -> Result<Option<u64>> {
    match value {
        None | Some(0) | Some(-1) => Ok(None),
        Some(id) => {
            ensure!(id > 0, "invalid Garmin workout ID");
            Ok(Some(id as u64))
        }
    }
}

/// Connect's single-activity summary; the aerobic Training Effect is `trainingEffect` there.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteActivityDetail {
    activity_id: u64,
    #[serde(rename = "summaryDTO")]
    summary: Option<RemoteSummary>,
    workout_id: Option<i64>,
    #[serde(rename = "metadataDTO")]
    metadata: Option<RemoteMetadata>,
}
#[derive(Deserialize)]
struct RemoteSummary {
    #[serde(rename = "averageHR")]
    average_hr: Option<f64>,
    #[serde(rename = "maxHR")]
    max_hr: Option<f64>,
    calories: Option<f64>,
    #[serde(rename = "trainingEffect")]
    aerobic: Option<f64>,
    #[serde(rename = "anaerobicTrainingEffect")]
    anaerobic: Option<f64>,
    #[serde(rename = "trainingEffectLabel")]
    label: Option<String>,
    #[serde(rename = "activityTrainingLoad")]
    load: Option<f64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteMetadata {
    associated_workout_id: Option<i64>,
}

/// Decode one Connect activity summary and its zone list into details.
pub(super) fn decode(id: u64, activity: &Value, zones: &Value) -> Result<ActivityDetails> {
    let remote = RemoteActivityDetail::deserialize(activity)
        .map_err(|_| anyhow::anyhow!("Garmin returned an unexpected activity summary"))?;
    ensure!(
        remote.activity_id == id,
        "activity summary belongs to a different activity"
    );
    let summary = remote.summary.unwrap_or(RemoteSummary {
        average_hr: None,
        max_hr: None,
        calories: None,
        aerobic: None,
        anaerobic: None,
        label: None,
        load: None,
    });
    let workout_id = remote
        .workout_id
        .or(remote.metadata.and_then(|m| m.associated_workout_id));
    Ok(ActivityDetails {
        avg_hr_bpm: heart_rate(summary.average_hr)?,
        max_hr_bpm: heart_rate(summary.max_hr)?,
        hr_zones_seconds: zone_times(zones)?,
        calories_kcal: bounded(summary.calories, 100_000.0, "calories")?,
        aerobic_training_effect: bounded(summary.aerobic, 5.0, "Training Effect")?,
        anaerobic_training_effect: bounded(summary.anaerobic, 5.0, "Training Effect")?,
        training_effect_label: label(summary.label)?,
        training_load: bounded(summary.load, 10_000.0, "training load")?,
        workout_id: workout(workout_id)?,
        swimming: None,
    })
}

/// `hrTimeInZones`: one row per zone with `zoneNumber` 1..=5 and `secsInZone`.
fn zone_times(value: &Value) -> Result<[Option<f64>; 5]> {
    let mut zones = [None; 5];
    if value.is_null() {
        return Ok(zones);
    }
    let rows = value.as_array().context("expected heart-rate zone list")?;
    ensure!(rows.len() <= 10, "unexpected heart-rate zone count");
    for row in rows {
        let number = row["zoneNumber"]
            .as_u64()
            .context("missing heart-rate zone number")?;
        ensure!((1..=5).contains(&number), "unsupported heart-rate zone");
        let slot = &mut zones[number as usize - 1];
        ensure!(slot.is_none(), "duplicate heart-rate zone");
        *slot = zone(row["secsInZone"].as_f64())?;
    }
    Ok(zones)
}

impl ConnectApi {
    fn read_details(&self, id: u64, sport: &str) -> Result<ActivityDetails> {
        let activity: Value = self.http.json(
            Method::GET,
            &format!("/activity-service/activity/{id}"),
            &[],
            None,
        )?;
        let zones: Value = self.http.json(
            Method::GET,
            &format!("/activity-service/activity/{id}/hrTimeInZones"),
            &[],
            None,
        )?;
        let mut details = decode(id, &activity, &zones)?;
        if sport == POOL_SWIM_SPORT {
            let splits: Value = self.http.json(
                Method::GET,
                &format!("/activity-service/activity/{id}/splits"),
                &[],
                None,
            )?;
            details.swimming = super::swimming::decode(&activity["summaryDTO"], &splits)?;
        }
        Ok(details)
    }
}

impl ActivityDetailsSource for ConnectApi {
    fn details(&self, garmin_id: u64, sport: &str) -> Result<ActivityDetails, HistoryError> {
        self.read_details(garmin_id, sport)
            .map_err(|error| HistoryError::Upstream(format!("{error:#}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn list_details_keep_absent_values_null_and_reject_out_of_range() -> Result<()> {
        let row: ListDetails = serde_json::from_value(json!({
            "averageHR": 112.0, "maxHR": 151.0, "calories": 310.0,
            "aerobicTrainingEffect": 2.4, "anaerobicTrainingEffect": 0.0,
            "trainingEffectLabel": "AEROBIC_BASE", "activityTrainingLoad": 48.7,
            "hrTimeInZone_1": 300.5, "hrTimeInZone_2": 600.0, "hrTimeInZone_3": -1.0,
            "workoutId": 1234
        }))?;
        let details = row.validate()?;
        assert_eq!(details.avg_hr_bpm, Some(112.0));
        assert_eq!(details.anaerobic_training_effect, Some(0.0));
        assert_eq!(
            details.hr_zones_seconds,
            [Some(300.5), Some(600.0), None, None, None]
        );
        assert_eq!(details.workout_id, Some(1234));
        let empty: ListDetails = serde_json::from_value(json!({}))?;
        assert!(empty.validate()?.is_empty());
        let bad: ListDetails = serde_json::from_value(json!({"maxHR": 900.0}))?;
        assert!(bad.validate().is_err());
        let bad: ListDetails = serde_json::from_value(json!({"aerobicTrainingEffect": 7.5}))?;
        assert!(bad.validate().is_err());
        Ok(())
    }

    #[test]
    fn connect_summary_and_zone_list_decode_by_zone_number() -> Result<()> {
        let activity = json!({"activityId": 77, "summaryDTO": {"averageHR": 120.0, "maxHR": 160.0,
            "calories": 400.0, "trainingEffect": 3.1, "anaerobicTrainingEffect": 1.2,
            "trainingEffectLabel": "TEMPO", "activityTrainingLoad": 90.0},
            "metadataDTO": {"associatedWorkoutId": 55}});
        let zones = json!([{"zoneNumber": 2, "secsInZone": 60.0, "zoneLowBoundary": 110},
            {"zoneNumber": 5, "secsInZone": 5.5, "zoneLowBoundary": 170}]);
        let details = decode(77, &activity, &zones)?;
        assert_eq!(details.aerobic_training_effect, Some(3.1));
        assert_eq!(
            details.hr_zones_seconds,
            [None, Some(60.0), None, None, Some(5.5)]
        );
        assert_eq!(details.workout_id, Some(55));
        assert!(decode(78, &activity, &zones).is_err());
        assert!(
            decode(
                77,
                &activity,
                &json!([{"zoneNumber": 6, "secsInZone": 1.0}])
            )
            .is_err()
        );
        assert!(
            decode(
                77,
                &activity,
                &json!([{"zoneNumber": 1, "secsInZone": 1.0}, {"zoneNumber": 1, "secsInZone": 2.0}])
            )
            .is_err()
        );
        Ok(())
    }
}
