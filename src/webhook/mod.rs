//! src/webhook/mod.rs is the outgoing webhook's pure contract: the schema-1 body built from a
//! journal event, the `v1` HMAC-SHA256 signature over `timestamp + "." + body`, and the retry
//! decision for each attempt. Sending, clocks and storage stay in the interface adapter.

use crate::events::Event;
use anyhow::{Result, ensure};
use serde_json::json;

/// Name of the signing secret in the profile's private garmin.env.
pub const SECRET_KEY: &str = "STRIDE_WEBHOOK_SECRET";
/// The longest retry delay, whatever the attempt count or Retry-After says.
pub const MAX_BACKOFF_SECONDS: u64 = 3600;
/// Largest request body.
pub const MAX_BODY_BYTES: usize = 1024;

/// The body for one event: identifiers, type, date and the whitelisted payload only.
pub fn body(event: &Event, profile: &str) -> Result<Vec<u8>> {
    sized(json!({
        "schema": 1,
        "event_id": event.event_id,
        "seq": event.seq,
        "type": event.kind.as_str(),
        "occurred_at": event.occurred_at,
        "profile": profile,
        "date": event.date,
        "data": event.data,
    }))
}

/// A `ping` body for `stride webhook test`; receivers may ignore it.
pub fn ping(event_id: &str, occurred_at: &str, profile: &str) -> Result<Vec<u8>> {
    sized(json!({
        "schema": 1,
        "event_id": event_id,
        "seq": 0,
        "type": "ping",
        "occurred_at": occurred_at,
        "profile": profile,
        "date": null,
        "data": {},
    }))
}

fn sized(value: serde_json::Value) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(&value)?;
    ensure!(body.len() <= MAX_BODY_BYTES, "webhook body exceeds 1 KiB");
    Ok(body)
}

/// `v1=` and the lowercase hex HMAC-SHA256 of `timestamp + "." + body` under the secret.
pub fn signature(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    let mut context = ring::hmac::Context::with_key(&key);
    context.update(timestamp.to_string().as_bytes());
    context.update(b".");
    context.update(body);
    let tag = context.sign();
    let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("v1={hex}")
}

/// What to do after one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Delivered,
    /// Try again after this many seconds.
    Retry(u64),
    /// Stop: the receiver refused it, or the attempts are used up.
    Dead,
}

/// Decide after an attempt that ended with `status` (`None`: network error or timeout).
/// `attempts` counts every attempt so far, this one included. `jitter` is in -1.0..=1.0.
pub fn verdict(
    status: Option<u16>,
    attempts: u32,
    max_attempts: u32,
    base_seconds: u64,
    retry_after: Option<u64>,
    jitter: f64,
) -> Verdict {
    match status {
        Some(200..=299) => return Verdict::Delivered,
        Some(408 | 429) | Some(500..=599) | None => {}
        Some(_) => return Verdict::Dead,
    }
    if attempts >= max_attempts {
        return Verdict::Dead;
    }
    let exponent = attempts.saturating_sub(1).min(16);
    let backoff = base_seconds
        .saturating_mul(1 << exponent)
        .min(MAX_BACKOFF_SECONDS);
    let spread = backoff as f64 * 0.2 * jitter.clamp(-1.0, 1.0);
    let delay = (backoff as f64 + spread).round().max(1.0) as u64;
    // A receiver asking for a longer pause gets it, within the same ceiling.
    Verdict::Retry(delay.max(retry_after.unwrap_or(0)).min(MAX_BACKOFF_SECONDS))
}

/// Whether the secret is usable: at least 16 bytes, no surrounding whitespace.
pub fn valid_secret(secret: &str) -> bool {
    secret.len() >= 16 && secret.trim() == secret
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{EventData, EventState, EventType};

    #[test]
    fn signature_matches_an_independent_hmac_and_breaks_on_any_change() {
        // python3 -c 'import hmac,hashlib;print(hmac.new(b"fixture-secret-never-real",
        //   b"1764694211.{\"seq\":1}",hashlib.sha256).hexdigest())'
        let expected = "v1=758ff1c18291bb1175e8775884742a43d4f5f52865fb21b3d38a4997456e4fda";
        let body = br#"{"seq":1}"#;
        let secret = b"fixture-secret-never-real";
        let signed = signature(secret, 1_764_694_211, body);
        assert_eq!(signed, expected);
        assert_ne!(signed, signature(secret, 1_764_694_212, body));
        assert_ne!(signed, signature(secret, 1_764_694_211, br#"{"seq":2}"#));
        assert_ne!(
            signed,
            signature(b"another-secret-never-real", 1_764_694_211, body)
        );
    }

    #[test]
    fn retries_back_off_to_the_cap_and_refusals_or_the_last_attempt_are_dead() {
        let decide = |status, attempts| verdict(status, attempts, 8, 30, None, 0.0);
        assert_eq!(decide(Some(204), 1), Verdict::Delivered);
        assert_eq!(decide(Some(500), 1), Verdict::Retry(30));
        assert_eq!(decide(None, 2), Verdict::Retry(60));
        assert_eq!(decide(Some(429), 3), Verdict::Retry(120));
        assert_eq!(decide(Some(408), 7), Verdict::Retry(1920));
        assert_eq!(decide(Some(503), 8), Verdict::Dead);
        assert_eq!(decide(Some(400), 1), Verdict::Dead);
        assert_eq!(decide(Some(410), 1), Verdict::Dead);
        assert_eq!(
            verdict(Some(500), 1, 20, 3000, None, 0.0),
            Verdict::Retry(3000)
        );
        assert_eq!(
            verdict(Some(500), 3, 20, 3000, None, 0.0),
            Verdict::Retry(3600)
        );
        // Jitter stays within 20%; Retry-After can only lengthen the wait.
        assert_eq!(
            verdict(Some(500), 1, 8, 100, None, 1.0),
            Verdict::Retry(120)
        );
        assert_eq!(
            verdict(Some(500), 1, 8, 100, None, -1.0),
            Verdict::Retry(80)
        );
        assert_eq!(
            verdict(Some(429), 1, 8, 30, Some(300), 0.0),
            Verdict::Retry(300)
        );
        assert_eq!(
            verdict(Some(429), 1, 8, 30, Some(5), 0.0),
            Verdict::Retry(30)
        );
        assert_eq!(
            verdict(Some(429), 1, 8, 30, Some(99_999), 0.0),
            Verdict::Retry(3600)
        );
    }

    #[test]
    fn the_body_carries_only_identifiers_and_fits_one_kibibyte() -> Result<()> {
        let event = Event {
            seq: 412,
            event_id: "0a0b00000000000000000000000000aa".into(),
            kind: EventType::ActivityCreated,
            occurred_at: "2026-12-02T16:50:11.000Z".into(),
            date: Some("2026-12-02".into()),
            data: EventData {
                garmin_id: Some("900000000001".into()),
                sport: Some("strength_training".into()),
                ..EventData::default()
            },
            state: EventState::Pending,
            attempts: 0,
            next_attempt_at: None,
            last_status: None,
            delivered_at: None,
        };
        let value: serde_json::Value = serde_json::from_slice(&body(&event, "owner")?)?;
        assert_eq!(
            value,
            json!({"schema":1,"event_id":"0a0b00000000000000000000000000aa","seq":412,
                "type":"activity_created","occurred_at":"2026-12-02T16:50:11.000Z",
                "profile":"owner","date":"2026-12-02",
                "data":{"garmin_id":"900000000001","sport":"strength_training"}})
        );
        assert!(!valid_secret("short"));
        assert!(!valid_secret(" fixture-secret-never-real"));
        assert!(valid_secret("fixture-secret-never-real"));
        Ok(())
    }
}
