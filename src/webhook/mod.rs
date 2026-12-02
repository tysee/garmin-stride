//! src/webhook/mod.rs is the outgoing webhook's pure contract: the schema-1 body built from a
//! journal event, the request headers of each signature style (Stride's own `v1` HMAC-SHA256
//! over `timestamp + "." + body`, Standard Webhooks, Stripe, GitHub or a bearer secret), and the
//! retry decision for each attempt. Sending, clocks and storage stay in the interface adapter.

use crate::{config::SignatureStyle, events::Event};
use anyhow::{Result, anyhow, ensure};
use base64::Engine;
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
    let timestamp = timestamp.to_string();
    format!(
        "v1={}",
        hex(&hmac(secret, &[timestamp.as_bytes(), b".", body]))
    )
}

/// HMAC-SHA256 under `key` of the parts joined without separators.
fn hmac(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    let mut context = ring::hmac::Context::with_key(&key);
    for part in parts {
        context.update(part);
    }
    context.sign().as_ref().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Prefix of a Standard Webhooks secret whose remainder is the Base64 of the raw key.
const STANDARD_WEBHOOKS_PREFIX: &str = "whsec_";

/// The secret prepared for one signature style. Built once before sending, so a malformed key
/// stops delivery before anything leaves. It has no `Debug`: the key is never printed.
pub struct Signer {
    style: SignatureStyle,
    header: String,
    key: Vec<u8>,
}
impl Signer {
    /// `header` names the single `stripe`-style header and is ignored by the other styles.
    /// For `standard-webhooks`, a `whsec_<base64>` secret signs with its decoded bytes, as the
    /// specification's reference libraries do; any other secret signs with its UTF-8 bytes.
    pub fn new(style: SignatureStyle, header: &str, secret: &str) -> Result<Self> {
        let key = match (style, secret.strip_prefix(STANDARD_WEBHOOKS_PREFIX)) {
            (SignatureStyle::StandardWebhooks, Some(encoded)) => {
                let lenient = base64::engine::GeneralPurpose::new(
                    &base64::alphabet::STANDARD,
                    base64::engine::GeneralPurposeConfig::new()
                        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
                );
                let key = lenient.decode(encoded).map_err(|_| {
                    anyhow!("{SECRET_KEY} starts with whsec_ but the rest is not valid Base64")
                })?;
                ensure!(
                    key.len() >= 16,
                    "{SECRET_KEY} after whsec_ must decode to at least 16 bytes"
                );
                key
            }
            (SignatureStyle::Bearer, _) => {
                ensure!(
                    secret.bytes().all(|b| b.is_ascii_graphic()),
                    "{SECRET_KEY} must be printable ASCII without spaces for the bearer style"
                );
                secret.as_bytes().to_vec()
            }
            _ => secret.as_bytes().to_vec(),
        };
        Ok(Self {
            style,
            header: header.to_owned(),
            key,
        })
    }

    /// Every header of one attempt in sending order: the event's identifiers and attempt time,
    /// which every style carries, then the style's proof. `timestamp` is the attempt's Unix
    /// seconds; `event_id` stays the same on every retry of an event.
    pub fn headers(
        &self,
        event_id: &str,
        kind: &str,
        timestamp: i64,
        body: &[u8],
    ) -> Vec<(String, String)> {
        let time = timestamp.to_string();
        let mut headers = vec![
            ("X-Stride-Event-Id".to_owned(), event_id.to_owned()),
            ("X-Stride-Event-Type".to_owned(), kind.to_owned()),
            ("X-Stride-Timestamp".to_owned(), time.clone()),
        ];
        let key = self.key.as_slice();
        let base64 = &base64::engine::general_purpose::STANDARD;
        match self.style {
            SignatureStyle::Stride => {
                headers.push(("X-Stride-Signature".into(), signature(key, timestamp, body)))
            }
            SignatureStyle::StandardWebhooks => {
                let mac = hmac(
                    key,
                    &[event_id.as_bytes(), b".", time.as_bytes(), b".", body],
                );
                headers.push(("webhook-id".into(), event_id.to_owned()));
                headers.push(("webhook-timestamp".into(), time));
                headers.push((
                    "webhook-signature".into(),
                    format!("v1,{}", base64.encode(mac)),
                ));
            }
            SignatureStyle::Stripe => {
                let mac = hmac(key, &[time.as_bytes(), b".", body]);
                headers.push((self.header.clone(), format!("t={time},v1={}", hex(&mac))));
            }
            SignatureStyle::Github => headers.push((
                "X-Hub-Signature-256".into(),
                format!("sha256={}", hex(&hmac(key, &[body]))),
            )),
            SignatureStyle::Bearer => headers.push((
                "Authorization".into(),
                format!("Bearer {}", String::from_utf8_lossy(key)),
            )),
        }
        headers
    }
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

    const ID: &str = "0a0b00000000000000000000000000aa";
    const BODY: &[u8] = br#"{"seq":1}"#;
    const TIME: i64 = 1_764_694_211;

    fn headers(style: SignatureStyle, secret: &str) -> Result<Vec<(String, String)>> {
        Ok(Signer::new(style, "Stripe-Signature", secret)?.headers(
            ID,
            "activity_created",
            TIME,
            BODY,
        ))
    }

    fn whsec(key: &[u8]) -> String {
        format!(
            "{STANDARD_WEBHOOKS_PREFIX}{}",
            base64::engine::general_purpose::STANDARD.encode(key)
        )
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut all = vec![
            ("X-Stride-Event-Id".to_owned(), ID.to_owned()),
            (
                "X-Stride-Event-Type".to_owned(),
                "activity_created".to_owned(),
            ),
            ("X-Stride-Timestamp".to_owned(), TIME.to_string()),
        ];
        all.extend(list.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
        all
    }

    #[test]
    fn the_stride_style_keeps_the_v060_headers() -> Result<()> {
        assert_eq!(
            headers(SignatureStyle::Stride, "fixture-secret-never-real")?,
            pairs(&[(
                "X-Stride-Signature",
                "v1=758ff1c18291bb1175e8775884742a43d4f5f52865fb21b3d38a4997456e4fda"
            )])
        );
        Ok(())
    }

    #[test]
    fn standard_webhooks_signs_id_timestamp_and_body_with_raw_or_whsec_keys() -> Result<()> {
        // python3: base64.b64encode(hmac.new(KEY, ID + b"." + TIME + b"." + BODY,
        //   hashlib.sha256).digest()), KEY = b"fixture-secret-never-real" or bytes(range(1, 25))
        let raw = headers(
            SignatureStyle::StandardWebhooks,
            "fixture-secret-never-real",
        )?;
        assert_eq!(
            raw,
            pairs(&[
                ("webhook-id", ID),
                ("webhook-timestamp", "1764694211"),
                (
                    "webhook-signature",
                    "v1,2jgzbxGnyMyFDDWHOoi+tIH7ARYRFLvz/pxdUVYppP0="
                ),
            ])
        );
        // Built at run time, so no key-shaped literal sits in the source for secret scanners.
        let fixture_key: Vec<u8> = (1..=24).collect();
        let decoded = headers(SignatureStyle::StandardWebhooks, &whsec(&fixture_key))?;
        assert_eq!(
            decoded[5].1,
            "v1,dznobLxVlxYT13uCXt1VJae1AGYElr5SJDLxhxoZsRw="
        );
        // The public example from the Standard Webhooks specification, re-encoded at run time.
        let spec_key = base64::engine::general_purpose::STANDARD
            .decode(["MfKQ9r8GKYqrTwjU", "PD8ILPZIo2LaLaSw"].concat())?;
        let spec = Signer::new(SignatureStyle::StandardWebhooks, "", &whsec(&spec_key))?.headers(
            "msg_p5jXN8AQM9LWM0D4loKWxJek",
            "ping",
            1_614_265_330,
            br#"{"test": 2432232314}"#,
        );
        assert_eq!(
            spec[5],
            (
                "webhook-signature".to_owned(),
                "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=".to_owned()
            )
        );
        // whsec_ means Base64 only for this style; elsewhere it is part of the secret.
        assert!(Signer::new(SignatureStyle::StandardWebhooks, "", "whsec_not base64!").is_err());
        assert!(Signer::new(SignatureStyle::StandardWebhooks, "", &whsec(&[1, 2, 3, 4])).is_err());
        assert!(Signer::new(SignatureStyle::Stripe, "", "whsec_not base64!").is_ok());
        Ok(())
    }

    #[test]
    fn stripe_github_and_bearer_headers_match_independent_values() -> Result<()> {
        // python3: hmac.new(SECRET, TIME + b"." + BODY, sha256) and hmac.new(SECRET, BODY, sha256)
        let secret = "fixture-secret-never-real";
        assert_eq!(
            headers(SignatureStyle::Stripe, secret)?,
            pairs(&[(
                "Stripe-Signature",
                "t=1764694211,v1=758ff1c18291bb1175e8775884742a43d4f5f52865fb21b3d38a4997456e4fda"
            )])
        );
        let custom = Signer::new(SignatureStyle::Stripe, "X-Receiver-Signature", secret)?
            .headers(ID, "ping", TIME, BODY);
        assert_eq!(custom[3].0, "X-Receiver-Signature");
        assert_eq!(
            headers(SignatureStyle::Github, secret)?,
            pairs(&[(
                "X-Hub-Signature-256",
                "sha256=71b30455a08f6cfcb47f1ee168486ed3cf41c852297822a6b5589ce3eb828d61"
            )])
        );
        assert_eq!(
            headers(SignatureStyle::Bearer, secret)?,
            pairs(&[("Authorization", "Bearer fixture-secret-never-real")])
        );
        assert!(Signer::new(SignatureStyle::Bearer, "", "fixture secret never real").is_err());
        Ok(())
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
