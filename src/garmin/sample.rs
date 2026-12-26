//! src/garmin/sample.rs reads one Garmin response read-only and reduces it to its key/type
//! tree, so a live response format can be pinned in a fixture without copying values, names
//! or identifiers. Nothing is stored; keys that are not plain identifiers are masked.

use super::{ConnectApi, PersonalApi};
use crate::{
    config::{GarminAuthSettings, GarminSettings},
    health::Date,
};
use anyhow::{Context, Result, ensure};
use reqwest::Method;
use serde_json::{Map, Value};

/// Which Garmin response to describe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleKind {
    ActivityList,
    Activity,
    HrZones,
    ExerciseSets,
    Splits,
    Weight,
}
/// Which authenticated client reads it; Connect-only resources ignore Personal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleClient {
    Personal,
    Connect,
}
/// One explicit sample request; `id` is required for per-activity kinds.
pub struct SampleRequest {
    pub kind: SampleKind,
    pub client: SampleClient,
    pub id: Option<u64>,
    pub date: Option<Date>,
}

const MAX_DEPTH: usize = 12;
const MAX_ARRAY_ITEMS: usize = 50;

/// Read the response and return its shape; values never leave this function.
pub fn sample(
    settings: &GarminSettings,
    auth: &GarminAuthSettings,
    personal_key: Option<&str>,
    request: &SampleRequest,
) -> Result<Value> {
    let id = || {
        request
            .id
            .filter(|id| *id > 0)
            .context("--id with a Garmin activity ID is required for this kind")
    };
    let (path, query, connect_only) = match request.kind {
        SampleKind::ActivityList => {
            let mut query = vec![("start", "0".to_owned()), ("limit", "5".to_owned())];
            if let Some(date) = request.date {
                query.extend([
                    ("startDate", date.to_string()),
                    ("endDate", date.to_string()),
                ]);
            }
            (
                "/activitylist-service/activities/search/activities".to_owned(),
                query,
                false,
            )
        }
        SampleKind::Activity => (
            format!("/activity-service/activity/{}", id()?),
            vec![],
            true,
        ),
        SampleKind::HrZones => (
            format!("/activity-service/activity/{}/hrTimeInZones", id()?),
            vec![],
            true,
        ),
        SampleKind::ExerciseSets => (
            format!("/activity-service/activity/{}/exerciseSets", id()?),
            vec![],
            true,
        ),
        SampleKind::Splits => (
            format!("/activity-service/activity/{}/splits", id()?),
            vec![],
            true,
        ),
        SampleKind::Weight => {
            let date = request.date.context("--date is required for weight")?;
            (
                format!("/weight-service/weight/range/{date}/{date}"),
                vec![("includeAll", "true".to_owned())],
                false,
            )
        }
    };
    let data = if connect_only || request.client == SampleClient::Connect {
        ConnectApi::connect(settings, auth)?
            .http
            .request(Method::GET, &path, &query, None)?
    } else {
        let key = personal_key.context("the Personal API client needs GARMIN_PERSONAL_API_KEY")?;
        PersonalApi::connect(settings, key)?
            .http
            .request(Method::GET, &path, &query, None)?
    };
    if data.is_empty() {
        return Ok(Value::String("empty".into()));
    }
    let value: Value = serde_json::from_slice(&data)
        .map_err(|_| anyhow::anyhow!("Garmin returned a response that is not JSON"))?;
    shape(&value, 0)
}

/// Reduce a JSON value to types; objects keep identifier keys, arrays merge item shapes.
pub fn shape(value: &Value, depth: usize) -> Result<Value> {
    ensure!(depth <= MAX_DEPTH, "Garmin response nests too deeply");
    Ok(match value {
        Value::Null => "null".into(),
        Value::Bool(_) => "bool".into(),
        Value::Number(_) => "number".into(),
        Value::String(_) => "string".into(),
        Value::Array(items) => {
            let mut merged: Option<Value> = None;
            for item in items.iter().take(MAX_ARRAY_ITEMS) {
                let item = shape(item, depth + 1)?;
                merged = Some(match merged {
                    None => item,
                    Some(previous) => merge(previous, item),
                });
            }
            let mut object = Map::new();
            object.insert(
                "array".into(),
                merged.unwrap_or_else(|| Value::String("empty".into())),
            );
            Value::Object(object)
        }
        Value::Object(fields) => {
            let mut object = Map::new();
            for (key, value) in fields {
                let key = if identifier(key) {
                    key.clone()
                } else {
                    "<masked-key>".into()
                };
                let value = shape(value, depth + 1)?;
                let merged = match object.remove(&key) {
                    Some(previous) => merge(previous, value),
                    None => value,
                };
                object.insert(key, merged);
            }
            Value::Object(object)
        }
    })
}

/// Field names are identifiers; dates, IDs and free text used as keys are masked.
fn identifier(key: &str) -> bool {
    let mut chars = key.chars();
    key.len() <= 64
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn merge(left: Value, right: Value) -> Value {
    match (left, right) {
        (left, right) if left == right => left,
        (Value::Object(mut left), Value::Object(right)) => {
            for (key, value) in right {
                let merged = match left.remove(&key) {
                    Some(previous) => merge(previous, value),
                    None => value,
                };
                left.insert(key, merged);
            }
            Value::Object(left)
        }
        (left, right) => {
            let mut names: Vec<String> = [left, right]
                .iter()
                .flat_map(|v| match v {
                    Value::String(text) => text.split('|').map(str::to_owned).collect(),
                    other => vec![other.to_string()],
                })
                .collect();
            names.sort();
            names.dedup();
            Value::String(names.join("|"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shape_keeps_field_names_and_drops_every_value() -> Result<()> {
        let value = json!([
            {"activityName": "Private name", "averageHR": 120.5, "workoutId": null,
             "2026-12-02": {"x": 1}, "nested": {"ownerFullName": "Someone"}},
            {"activityName": "Other", "averageHR": null, "workoutId": 7, "extra": [1, 2]}
        ]);
        let tree = shape(&value, 0)?;
        let text = tree.to_string();
        assert!(!text.contains("Private") && !text.contains("Someone") && !text.contains("120"));
        assert!(!text.contains("2026-12-02"));
        assert_eq!(tree["array"]["activityName"], "string");
        assert_eq!(tree["array"]["averageHR"], "null|number");
        assert_eq!(tree["array"]["workoutId"], "null|number");
        assert_eq!(tree["array"]["<masked-key>"]["x"], "number");
        assert_eq!(tree["array"]["extra"]["array"], "number");
        Ok(())
    }
}
