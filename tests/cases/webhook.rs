//! tests/cases/webhook.rs covers the outgoing webhook (issue #10) against a loopback receiver:
//! signed requests a receiver can verify, delivered events never sent again, retries that honour
//! Retry-After, refusals closed as dead, stale events expired unsent, `stride webhook test`, and
//! the `serve --transport http` sender. The secret never appears in any output.

use crate::common::{Fixture, mcp::HttpMcp};
use anyhow::{Context, Result, ensure};
use garmin_stride::{
    config::SignatureStyle,
    events::{EventState, NewEvent, SqliteEvents},
    secrets::profile_key_path,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const SECRET: &str = "fixture-webhook-secret-never-real";

/// One request as the receiver saw it: method, path, lowercase headers and body.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

/// Answers each request with the next scripted status (and optional Retry-After), in order.
struct Receiver {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    worker: Option<JoinHandle<Result<()>>>,
}
impl Receiver {
    fn start(script: Vec<(u16, Option<&'static str>)>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}/hooks/stride", listener.local_addr()?);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let worker = thread::spawn(move || -> Result<()> {
            for (status, retry_after) in script {
                let deadline = Instant::now() + Duration::from_secs(20);
                let (stream, _) = loop {
                    match listener.accept() {
                        Ok(pair) => break pair,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(10))
                        }
                        Err(e) => return Err(e.into()),
                    }
                };
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                let mut reader = BufReader::new(stream.try_clone()?);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let path = parts.next().unwrap_or_default().to_owned();
                let mut headers = HashMap::new();
                loop {
                    line.clear();
                    reader.read_line(&mut line)?;
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
                    }
                }
                let length = headers
                    .get("content-length")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0; length];
                reader.read_exact(&mut body)?;
                record
                    .lock()
                    .map_err(|_| anyhow::anyhow!("receiver lock"))?
                    .push(Seen {
                        method,
                        path,
                        headers,
                        body: String::from_utf8(body)?,
                    });
                let extra = retry_after
                    .map(|v| format!("Retry-After: {v}\r\n"))
                    .unwrap_or_default();
                let mut stream = stream;
                write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
                )?;
                stream.flush()?;
            }
            Ok(())
        });
        Ok(Self {
            url,
            seen,
            worker: Some(worker),
        })
    }
    fn seen(&self) -> Result<Vec<Seen>> {
        Ok(self
            .seen
            .lock()
            .map_err(|_| anyhow::anyhow!("receiver lock"))?
            .clone())
    }
    fn finish(mut self) -> Result<()> {
        self.worker
            .take()
            .context("receiver already finished")?
            .join()
            .map_err(|_| anyhow::anyhow!("receiver panicked"))?
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take()
            && let Ok(Err(error)) = worker.join()
        {
            eprintln!("receiver cleanup: {error}");
        }
    }
}

/// Point the webhook at the receiver and save the profile's secret to its private garmin.env.
fn configure(fixture: &Fixture, url: &str, enabled: bool) -> Result<()> {
    configure_style(fixture, url, enabled, SignatureStyle::Stride, SECRET)
}

/// `configure` with another signature style and secret.
fn configure_style(
    fixture: &Fixture,
    url: &str,
    enabled: bool,
    style: SignatureStyle,
    secret: &str,
) -> Result<()> {
    let mut config = garmin_stride::config::Settings::load(&fixture.config)?;
    config.webhook.enabled = enabled;
    config.webhook.url = Some(url.into());
    config.webhook.timeout_seconds = 5;
    config.webhook.signature_style = style;
    std::fs::write(&fixture.config, toml::to_string(&config)?)?;
    let path = profile_key_path(&fixture.settings.database.path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        writeln!(file, "STRIDE_WEBHOOK_SECRET=\"{secret}\"")?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, format!("STRIDE_WEBHOOK_SECRET=\"{secret}\"\n"))?;
    Ok(())
}

/// Run the CLI; the secret must never reach its output either way.
fn stride(fixture: &Fixture, args: &[&str]) -> Result<(bool, Value, String)> {
    let output = fixture.command().args(args).output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    ensure!(!stdout.contains(SECRET) && !stderr.contains(SECRET));
    let value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    Ok((output.status.success(), value, stderr))
}

/// What a receiver does: recompute `v1=HMAC(secret, timestamp + "." + body)` and compare.
fn verify(seen: &Seen) -> Result<Value> {
    let timestamp: i64 = seen
        .headers
        .get("x-stride-timestamp")
        .context("timestamp header")?
        .parse()?;
    let expected =
        garmin_stride::webhook::signature(SECRET.as_bytes(), timestamp, seen.body.as_bytes());
    ensure!(seen.headers.get("x-stride-signature") == Some(&expected));
    ensure!((chrono::Utc::now().timestamp() - timestamp).abs() < 300);
    ensure!(seen.headers.get("content-type").map(String::as_str) == Some("application/json"));
    ensure!(seen.method == "POST" && seen.path == "/hooks/stride");
    let body: Value = serde_json::from_str(&seen.body)?;
    ensure!(seen.headers.get("x-stride-event-id").map(String::as_str) == body["event_id"].as_str());
    ensure!(seen.headers.get("x-stride-event-type").map(String::as_str) == body["type"].as_str());
    Ok(body)
}

#[test]
fn webhook_test_sends_a_signed_ping_and_reports_a_refusal() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    // No secret yet: a clear message naming the variable, nothing sent.
    let mut config = garmin_stride::config::Settings::load(&fixture.config)?;
    config.webhook.url = Some("https://127.0.0.1:9/hook".into());
    std::fs::write(&fixture.config, toml::to_string(&config)?)?;
    let (ok, _, stderr) = stride(&fixture, &["webhook", "test"])?;
    assert!(!ok && stderr.contains("STRIDE_WEBHOOK_SECRET"), "{stderr}");

    let receiver = Receiver::start(vec![(204, None), (401, None)])?;
    configure(&fixture, &receiver.url, false)?;
    let (ok, answer, stderr) = stride(&fixture, &["webhook", "test", "--profile", "owner"])?;
    assert!(ok, "{stderr}");
    assert_eq!(answer["delivered"], true);
    assert_eq!(answer["http_status"], 204);
    assert_eq!(answer["host"], "127.0.0.1");
    let (ok, answer, _) = stride(&fixture, &["webhook", "test"])?;
    assert!(!ok);
    assert_eq!(answer["delivered"], false);
    assert_eq!(answer["http_status"], 401);
    let seen = receiver.seen()?;
    receiver.finish()?;
    let ping = verify(&seen[0])?;
    assert_eq!(ping["type"], "ping");
    assert_eq!(ping["profile"], "owner");
    assert_eq!(ping["schema"], 1);
    assert_eq!(verify(&seen[1])?["profile"], "local");
    // The test ping is not a journal event.
    assert!(
        SqliteEvents::attach(fixture.settings.database.clone())
            .page(0, 100, None)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn due_events_are_delivered_once_retried_dead_or_expired() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let journal = SqliteEvents::attach(fixture.settings.database.clone());
    for event in [
        NewEvent::sleep_synced("2026-12-02", "2026-12-02T05:00:00.000Z"),
        NewEvent::weight_recorded(
            "2026-12-02",
            "2026-12-02T05:10:00.000Z",
            "2026-12-02T05:10:00.000Z",
        ),
        NewEvent::activity_created("31", "running", "2026-12-02", "2026-12-02T06:00:00.000Z"),
        // Two days old: past the 24-hour limit, closed as expired and never sent.
        NewEvent::sleep_synced("2026-11-30", "2026-11-30T05:00:00.000Z"),
    ] {
        assert!(journal.record_one(&event)?);
    }
    let receiver = Receiver::start(vec![
        (204, None),
        (500, Some("120")),
        (400, None),
        // The retried weight event, on the pass after its Retry-After.
        (200, None),
    ])?;
    configure(&fixture, &receiver.url, false)?;
    let pass = |at: &str| -> Result<Value> {
        let (ok, value, stderr) = stride(
            &fixture,
            &["webhook", "deliver", "--profile", "owner", "--at", at],
        )?;
        ensure!(ok, "{stderr}");
        Ok(value)
    };

    assert_eq!(pass("2026-12-02T17:00:00Z")?["delivered"], 1);
    let seen = receiver.seen()?;
    assert_eq!(seen.len(), 3);
    let bodies = seen.iter().map(verify).collect::<Result<Vec<_>>>()?;
    assert_eq!(
        bodies.iter().map(|b| b["type"].clone()).collect::<Vec<_>>(),
        [
            json!("sleep_synced"),
            json!("weight_recorded"),
            json!("activity_created")
        ]
    );
    assert_eq!(bodies[0]["profile"], "owner");
    assert_eq!(bodies[0]["date"], "2026-12-02");
    assert!(seen.iter().all(|s| s.body.len() <= 1024));
    let state = |seq: u64| -> Result<_> {
        let event = journal.get(seq)?.context("event")?;
        Ok((
            event.state,
            event.attempts,
            event.last_status,
            event.next_attempt_at,
        ))
    };
    assert_eq!(state(1)?, (EventState::Delivered, 1, Some(204), None));
    let (retry_state, attempts, status, next) = state(2)?;
    assert_eq!(
        (retry_state, attempts, status),
        (EventState::Pending, 1, Some(500))
    );
    // Retry-After (120 s) outweighs the first backoff (30 s with jitter).
    assert!(
        next.as_deref()
            .is_some_and(|n| n.starts_with("2026-12-02T17:02:0")),
        "{next:?}"
    );
    assert_eq!(state(3)?, (EventState::Dead, 1, Some(400), None));
    assert_eq!(state(4)?, (EventState::Expired, 0, None, None));

    // A minute later nothing is due: the delivered event is never sent again.
    assert_eq!(pass("2026-12-02T17:01:00Z")?["delivered"], 0);
    assert_eq!(receiver.seen()?.len(), 3);
    assert_eq!(pass("2026-12-02T17:03:00Z")?["delivered"], 1);
    let seen = receiver.seen()?;
    receiver.finish()?;
    assert_eq!(seen.len(), 4);
    // The retry is the same event: same id, so receivers can deduplicate.
    assert_eq!(verify(&seen[3])?["event_id"], bodies[1]["event_id"]);
    assert_eq!(state(2)?.0, EventState::Delivered);
    Ok(())
}

#[test]
fn the_http_server_sends_journal_events_by_itself_when_enabled() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let receiver = Receiver::start(vec![(202, None)])?;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let journal = SqliteEvents::attach(fixture.settings.database.clone());
    let http = HttpMcp::start_with(&fixture, 10, || {
        configure(&fixture, &receiver.url, true)?;
        journal.record_one(&NewEvent::sleep_synced("2026-12-02", &now))?;
        Ok(())
    })?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline
        && journal
            .get(1)?
            .is_none_or(|e| e.state != EventState::Delivered)
    {
        thread::sleep(Duration::from_millis(100));
    }
    let event = journal.get(1)?.context("event")?;
    assert_eq!(event.state, EventState::Delivered);
    let seen = receiver.seen()?;
    receiver.finish()?;
    // The server names the profile by its registered user.
    assert_eq!(verify(&seen[0])?["profile"], "owner");
    // The secret is not in capabilities or the server's own output.
    let capabilities = http.content("get_capabilities_v1", json!({}))?;
    assert!(!capabilities.to_string().contains(SECRET));
    assert_eq!(
        capabilities["toolset_version"],
        "2026-12-02-events-background.1"
    );
    // Stopping checks the logs for every credential, the webhook secret included.
    http.stop()?;
    let (ok, shown, _) = stride(&fixture, &["config", "show"])?;
    assert!(ok && !shown.to_string().contains(SECRET));
    Ok(())
}

/// The raw key of a fixture Standard Webhooks secret; `whsec()` gives its usual form. It is
/// encoded at run time so that no key-shaped literal sits in the source for secret scanners.
const WHSEC_KEY: &[u8] = b"fixture-key-never-real-24";

fn whsec() -> String {
    use base64::Engine;
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(WHSEC_KEY)
    )
}

#[test]
fn the_standard_webhooks_style_signs_id_timestamp_and_body_and_keeps_the_id_on_retry() -> Result<()>
{
    let fixture = Fixture::new()?;
    fixture.init()?;
    let journal = SqliteEvents::attach(fixture.settings.database.clone());
    assert!(journal.record_one(&NewEvent::sleep_synced(
        "2026-12-02",
        "2026-12-02T05:00:00.000Z"
    ))?);
    let receiver = Receiver::start(vec![(503, None), (204, None)])?;
    configure_style(
        &fixture,
        &receiver.url,
        false,
        SignatureStyle::StandardWebhooks,
        &whsec(),
    )?;
    for at in ["2026-12-02T17:00:00Z", "2026-12-02T18:00:00Z"] {
        let (ok, _, stderr) = stride(
            &fixture,
            &["webhook", "deliver", "--profile", "owner", "--at", at],
        )?;
        ensure!(ok, "{stderr}");
    }
    let seen = receiver.seen()?;
    receiver.finish()?;
    assert_eq!(seen.len(), 2);
    // What a Standard Webhooks receiver does with the decoded key.
    use base64::Engine;
    let key = WHSEC_KEY;
    for request in &seen {
        let id = request.headers.get("webhook-id").context("webhook-id")?;
        let timestamp = request
            .headers
            .get("webhook-timestamp")
            .context("webhook-timestamp")?;
        let mac = ring::hmac::sign(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key),
            format!("{id}.{timestamp}.{}", request.body).as_bytes(),
        );
        let expected = format!(
            "v1,{}",
            base64::engine::general_purpose::STANDARD.encode(mac.as_ref())
        );
        assert_eq!(request.headers.get("webhook-signature"), Some(&expected));
        let body: Value = serde_json::from_str(&request.body)?;
        assert_eq!(body["event_id"].as_str(), Some(id.as_str()));
        assert!(!request.headers.contains_key("x-stride-signature"));
    }
    // The retry is the same event under the same webhook-id.
    assert_eq!(seen[0].headers["webhook-id"], seen[1].headers["webhook-id"]);
    assert_eq!(
        journal.get(1)?.context("event")?.state,
        EventState::Delivered
    );
    Ok(())
}

#[test]
fn a_malformed_whsec_secret_sends_nothing_and_is_not_printed() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let journal = SqliteEvents::attach(fixture.settings.database.clone());
    assert!(journal.record_one(&NewEvent::sleep_synced(
        "2026-12-02",
        "2026-12-02T05:00:00.000Z"
    ))?);
    let secret = "whsec_fixture secret never real!";
    configure_style(
        &fixture,
        "http://127.0.0.1:9/hook",
        false,
        SignatureStyle::StandardWebhooks,
        secret,
    )?;
    for args in [
        &["webhook", "test"][..],
        &[
            "webhook",
            "deliver",
            "--profile",
            "owner",
            "--at",
            "2026-12-02T17:00:00Z",
        ][..],
    ] {
        let output = fixture.command().args(args).output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(
            stderr.contains("whsec_") && stderr.contains("Base64"),
            "{stderr}"
        );
        assert!(
            !stderr.contains(secret) && !String::from_utf8_lossy(&output.stdout).contains(secret)
        );
    }
    // Nothing was attempted: the event is still pending with no attempts.
    let event = journal.get(1)?.context("event")?;
    assert_eq!((event.state, event.attempts), (EventState::Pending, 0));
    Ok(())
}

#[test]
fn configs_without_the_new_sections_load_and_typos_in_them_are_refused() -> Result<()> {
    let fixture = Fixture::new()?;
    let example = include_str!("../../config.example.toml");
    let cut = example
        .find("\n# Background sync")
        .context("example has the scheduler section")?;
    let old = &example[..cut];
    assert!(!old.contains("[scheduler]") && !old.contains("[webhook]"));
    std::fs::write(&fixture.config, old)?;
    let settings = garmin_stride::config::Settings::load(&fixture.config)?;
    assert!(!settings.scheduler.enabled && !settings.webhook.enabled);
    assert_eq!(settings.scheduler.timezone, "Asia/Riyadh");
    assert!(settings.webhook.url.is_none());
    assert!(settings.scheduler.extra_ticks.is_empty());
    std::fs::write(
        &fixture.config,
        format!("{old}\n[scheduler]\nextra_ticks = [\"21:30\", \"06:15\"]\n"),
    )?;
    let extra = garmin_stride::config::Settings::load(&fixture.config)?
        .scheduler
        .extra_ticks;
    assert_eq!(extra.len(), 2);
    for (section, mistake) in [
        ("webhook", "enable = true"),
        ("webhook", "secret = \"never-here\""),
        ("webhook", "signature_style = \"svix\""),
        ("webhook", "signature_header = \"\""),
        ("webhook", "url = \"http://receiver.example/hook\""),
        ("scheduler", "timezone = \"Riyadh\""),
        ("scheduler", "day_interval = 60"),
        ("scheduler", "extra_ticks = [\"21:30\", \"21:30\"]"),
        ("scheduler", "extra_ticks = [\"9pm\"]"),
    ] {
        std::fs::write(&fixture.config, format!("{old}\n[{section}]\n{mistake}\n"))?;
        assert!(
            garmin_stride::config::Settings::load(&fixture.config).is_err(),
            "{section}: {mistake}"
        );
    }
    Ok(())
}

#[test]
fn the_server_logs_each_retry_and_delivery_with_its_attempt() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    // Two events: the first meets a server error, the second a rate limit; both then land.
    let receiver = Receiver::start(vec![
        (500, None),
        (429, Some("1")),
        (200, None),
        (200, None),
    ])?;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let journal = SqliteEvents::attach(fixture.settings.database.clone());
    let http = HttpMcp::start_with(&fixture, 10, || {
        configure(&fixture, &receiver.url, true)?;
        let mut config = garmin_stride::config::Settings::load(&fixture.config)?;
        config.webhook.backoff_base_seconds = 1;
        std::fs::write(&fixture.config, toml::to_string(&config)?)?;
        journal.record_one(&NewEvent::sleep_synced("2026-12-02", &now))?;
        journal.record_one(&NewEvent::weight_recorded("2026-12-02", &now, &now))?;
        Ok(())
    })?;
    // The sender polls every ten seconds: the retries go out on its second pass.
    let deadline = Instant::now() + Duration::from_secs(40);
    let delivered = || -> Result<bool> {
        Ok([1, 2].iter().all(|seq| {
            journal
                .get(*seq)
                .ok()
                .flatten()
                .is_some_and(|e| e.state == EventState::Delivered)
        }))
    };
    while Instant::now() < deadline && !delivered()? {
        thread::sleep(Duration::from_millis(200));
    }
    assert!(delivered()?, "events not delivered");
    receiver.finish()?;
    let logs = http.stop_logs()?;
    let retried = crate::common::mcp::lines(&logs, "webhook delivery will be retried");
    let summary: Vec<(Value, Value, Value, Value)> = retried
        .iter()
        .map(|l| {
            (
                l["seq"].clone(),
                l["status"].clone(),
                l["failure"].clone(),
                l["attempt"].clone(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (json!(1), json!(500), json!("server_error"), json!(1)),
            (json!(2), json!(429), json!("rate_limited"), json!(1)),
        ]
    );
    for line in &retried {
        assert_eq!(line["level"], "WARN");
        assert_eq!(line["user"], "owner");
        assert!(
            line["retry_in_s"].as_u64().is_some_and(|s| s >= 1),
            "{line}"
        );
        assert!(line["event_age_s"].is_i64() && line["duration_ms"].is_u64());
    }
    let sent = crate::common::mcp::lines(&logs, "webhook delivered");
    let summary: Vec<(Value, Value, Value)> = sent
        .iter()
        .map(|l| (l["seq"].clone(), l["status"].clone(), l["attempt"].clone()))
        .collect();
    assert_eq!(
        summary,
        [
            (json!(1), json!(200), json!(2)),
            (json!(2), json!(200), json!(2))
        ]
    );
    assert!(sent.iter().all(|l| l["level"] == "INFO"));
    Ok(())
}
