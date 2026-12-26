//! src/interface/output.rs renders concise terminal output or explicit JSON for CLI consumers.
//! Formatting stays at the edge; MCP continues to use its own structured responses.

use super::responses::{ActivityPage, StatusResponse};
use crate::{
    history::{Activity, HistorySummary},
    workouts::Device,
};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;
use std::fmt::Write as _;

pub(super) struct Output<'a> {
    pub json: bool,
    pub writer: &'a mut dyn std::io::Write,
}
impl Output<'_> {
    pub(super) fn activity_search(
        self,
        page: crate::history::ActivitySearchPage,
        offset: usize,
    ) -> Result<()> {
        let next = offset + page.activities.len();
        let mut human = Vec::new();
        Output {
            json: false,
            writer: &mut human,
        }
        .activities(page.activities.clone())?;
        let text = format!(
            "Matching saved activities: {}\n{}",
            page.total,
            String::from_utf8(human)?
        );
        let mut value = json!(ActivityPage::from(page.activities));
        value["total"] = json!(page.total);
        value["offset"] = json!(offset);
        value["next_offset"] = json!(((next as u64) < page.total).then_some(next));
        value["scope"] = json!("local_snapshot");
        self.message(&value, &text)
    }
    pub(super) fn message(self, value: &impl Serialize, human: &str) -> Result<()> {
        let mut output = self.writer;
        if self.json {
            serde_json::to_writer_pretty(&mut output, value).context("encoding CLI response")?;
            writeln!(output).context("writing CLI response")
        } else {
            writeln!(output, "{human}").context("writing CLI response")
        }
    }
    pub(super) fn status(self, summary: HistorySummary) -> Result<()> {
        let last = match &summary.last_sync {
            Some(sync) => format!(
                "{} ({} received, limit {})",
                sync.completed_at, sync.received_count, sync.requested_limit
            ),
            None => "never".into(),
        };
        let human = format!(
            "Stored activities: {}\nLast sync: {last}\nScope: imported recent pages",
            summary.activity_count
        );
        self.message(&StatusResponse::from(summary), &human)
    }
    pub(super) fn activities(self, activities: Vec<Activity>) -> Result<()> {
        let mut human = if activities.is_empty() {
            "No stored activities.".into()
        } else {
            format!("Activities: {}\n", activities.len())
        };
        for activity in &activities {
            let distance = match activity.distance_meters {
                Some(meters) => format!("{:.2} km", meters / 1000.0),
                None => "distance: no data".into(),
            };
            writeln!(
                human,
                "{} | {} | {:.1} min | {} | {}",
                activity.started_at,
                line(&activity.sport),
                activity.duration_seconds / 60.0,
                distance,
                line(&activity.name)
            )?;
        }
        self.message(&ActivityPage::from(activities), human.trim_end())
    }
    pub(super) fn devices(self, devices: Vec<Device>) -> Result<()> {
        let mut human = if devices.is_empty() {
            "No registered Garmin devices.".into()
        } else {
            format!("Registered devices: {}\n", devices.len())
        };
        for device in &devices {
            writeln!(human, "  {} (ID: {})", line(&device.model), device.id)?;
        }
        let rows: Vec<_> = devices
            .into_iter()
            .map(|d| json!({"device_id": d.id, "model": d.model}))
            .collect();
        self.message(&json!({"devices": rows}), human.trim_end())
    }
}

fn line(value: &str) -> String {
    value.chars().flat_map(char::escape_debug).collect()
}

/// Pool-swim totals and one line per interval; lengths stay in the JSON output.
fn swim_text(text: &mut String, swim: &crate::history::Swimming) {
    let number = |value: Option<f64>, unit: &str| {
        value.map_or_else(|| "not reported".to_owned(), |v| format!("{v:.0}{unit}"))
    };
    let effort = |e: &crate::history::SwimEffort| {
        let pace = e.pace_seconds_per_100m().map_or_else(
            || "not reported".to_owned(),
            |s| {
                let s = s.round() as u64;
                format!("{}:{:02} /100 m", s / 60, s % 60)
            },
        );
        format!(
            "distance {} {}, moving {}, rest {}, pace {pace}, strokes {}, SWOLF {}",
            number(e.distance_meters, " m"),
            e.stroke_type.as_deref().unwrap_or("(stroke not reported)"),
            number(e.moving_seconds, " s"),
            number(e.rest_seconds, " s"),
            number(e.strokes.map(f64::from), ""),
            number(e.swolf, "")
        )
    };
    let _ = writeln!(
        text,
        "Swim: pool {}, {}",
        number(swim.pool_length_meters, " m"),
        effort(&swim.total)
    );
    for (index, interval) in swim.intervals.iter().enumerate() {
        let _ = writeln!(text, "  {}. {}", index + 1, effort(&interval.effort));
    }
}

/// Human view of one activity's stored details; missing values read "not reported".
pub(super) fn details_text(view: &crate::history::ActivityDetailsView) -> String {
    let a = &view.activity;
    let mut text = format!(
        "{} | {} | {} | {}\n",
        a.garmin_id, a.name, a.sport, a.started_at
    );
    let Some(stored) = &view.details else {
        text.push_str("Details: not synced yet (stride garmin details ID imports them).");
        return text;
    };
    let d = &stored.details;
    if d.is_empty() {
        let _ = write!(
            text,
            "Details: Garmin reported none (synced {}).",
            stored.synced_at
        );
        return text;
    }
    let show = |value: Option<f64>, unit: &str| {
        value.map_or_else(|| "not reported".to_owned(), |v| format!("{v:.1}{unit}"))
    };
    let _ = writeln!(
        text,
        "Heart rate: avg {}, max {}",
        show(d.avg_hr_bpm, " bpm"),
        show(d.max_hr_bpm, " bpm")
    );
    let zones: Vec<String> = d
        .hr_zones_seconds
        .iter()
        .enumerate()
        .map(|(i, z)| format!("Z{} {}", i + 1, show(z.map(|s| s / 60.0), " min")))
        .collect();
    let _ = writeln!(text, "Zones: {}", zones.join(", "));
    let _ = writeln!(text, "Calories: {}", show(d.calories_kcal, " kcal"));
    let _ = writeln!(
        text,
        "Training Effect: aerobic {}, anaerobic {}{}",
        show(d.aerobic_training_effect, ""),
        show(d.anaerobic_training_effect, ""),
        d.training_effect_label
            .as_deref()
            .map(|l| format!(" ({l})"))
            .unwrap_or_default()
    );
    let _ = writeln!(text, "Training load: {}", show(d.training_load, ""));
    if let Some(swim) = &d.swimming {
        swim_text(&mut text, swim);
    }
    match (d.workout_id, &view.workout_name) {
        (Some(id), Some(name)) => {
            let _ = writeln!(text, "Workout: {name} (Garmin ID {id})");
        }
        (Some(id), None) => {
            let _ = writeln!(text, "Workout: Garmin ID {id} (not in the local library)");
        }
        _ => (),
    }
    let _ = write!(text, "Synced: {}", stored.synced_at);
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{SwimEffort, SwimInterval, Swimming};

    #[test]
    fn swim_text_shows_moving_pace_and_names_missing_values() {
        let swim = Swimming {
            pool_length_meters: Some(25.0),
            total: SwimEffort {
                stroke_type: Some("freestyle".into()),
                distance_meters: Some(50.0),
                moving_seconds: Some(62.0),
                rest_seconds: Some(20.0),
                strokes: Some(28),
                swolf: Some(45.0),
            },
            intervals: vec![SwimInterval::default()],
        };
        let mut text = String::new();
        swim_text(&mut text, &swim);
        assert_eq!(
            text,
            "Swim: pool 25 m, distance 50 m freestyle, moving 62 s, rest 20 s, pace 2:04 /100 m, strokes 28, SWOLF 45\n  \
             1. distance not reported (stroke not reported), moving not reported, rest not reported, pace not reported, strokes not reported, SWOLF not reported\n"
        );
    }
}
