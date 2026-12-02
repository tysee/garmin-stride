//! src/history/sqlite_details.rs stores per-activity details as a versioned JSON document
//! beside the summary row and reads them back with the linked library workout name.

use super::{ActivityDetails, StoredDetails};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Stored v1 document; every value is optional so an absent reading stays null.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailsDocument {
    version: u32,
    avg_hr_bpm: Option<f64>,
    max_hr_bpm: Option<f64>,
    hr_zones_seconds: [Option<f64>; 5],
    calories_kcal: Option<f64>,
    aerobic_training_effect: Option<f64>,
    anaerobic_training_effect: Option<f64>,
    training_effect_label: Option<String>,
    training_load: Option<f64>,
    workout_id: Option<u64>,
}

impl From<&ActivityDetails> for DetailsDocument {
    fn from(d: &ActivityDetails) -> Self {
        Self {
            version: 1,
            avg_hr_bpm: d.avg_hr_bpm,
            max_hr_bpm: d.max_hr_bpm,
            hr_zones_seconds: d.hr_zones_seconds,
            calories_kcal: d.calories_kcal,
            aerobic_training_effect: d.aerobic_training_effect,
            anaerobic_training_effect: d.anaerobic_training_effect,
            training_effect_label: d.training_effect_label.clone(),
            training_load: d.training_load,
            workout_id: d.workout_id,
        }
    }
}

impl TryFrom<DetailsDocument> for ActivityDetails {
    type Error = anyhow::Error;
    fn try_from(d: DetailsDocument) -> Result<Self> {
        ensure!(d.version == 1, "unsupported activity details document");
        Ok(Self {
            avg_hr_bpm: d.avg_hr_bpm,
            max_hr_bpm: d.max_hr_bpm,
            hr_zones_seconds: d.hr_zones_seconds,
            calories_kcal: d.calories_kcal,
            aerobic_training_effect: d.aerobic_training_effect,
            anaerobic_training_effect: d.anaerobic_training_effect,
            training_effect_label: d.training_effect_label,
            training_load: d.training_load,
            workout_id: d.workout_id,
        })
    }
}

/// Read one activity's stored details, if any were imported.
pub(super) fn read(connection: &Connection, garmin_id: &str) -> Result<Option<StoredDetails>> {
    let row: Option<(String, String)> = connection
        .query_row(
            "SELECT synced_at, document FROM activity_details WHERE garmin_id = ?1",
            [garmin_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .context("reading activity details")?;
    row.map(|(synced_at, text)| {
        let document: DetailsDocument =
            serde_json::from_str(&text).context("decoding activity details")?;
        Ok(StoredDetails {
            synced_at,
            details: document.try_into()?,
        })
    })
    .transpose()
}

/// Merge newly read details over the stored ones and write them in the caller's transaction.
pub(super) fn write(
    connection: &Connection,
    garmin_id: &str,
    details: &ActivityDetails,
    synced_at: &str,
) -> Result<()> {
    let merged = match read(connection, garmin_id)? {
        Some(previous) => details.clone().merged_over(&previous.details),
        None => details.clone(),
    };
    let document = serde_json::to_string(&DetailsDocument::from(&merged))?;
    connection
        .execute(
            "INSERT INTO activity_details (garmin_id, synced_at, document) VALUES (?1, ?2, ?3)
             ON CONFLICT(garmin_id) DO UPDATE SET synced_at = excluded.synced_at,
             document = excluded.document",
            params![garmin_id, synced_at, document],
        )
        .context("storing activity details")?;
    Ok(())
}

/// The full local library name of a linked workout, when that workout is stored.
pub(super) fn workout_name(connection: &Connection, workout_id: u64) -> Result<Option<String>> {
    let Ok(id) = i64::try_from(workout_id) else {
        return Ok(None);
    };
    connection
        .query_row(
            "SELECT name FROM workout_library WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .context("reading linked workout name")
}
