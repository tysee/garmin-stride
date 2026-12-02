//! tests/cases/webhook.rs covers the outgoing webhook (issue #10) against a loopback receiver:
//! signed requests a receiver can verify, delivered events never sent again, retries that honour
//! Retry-After, refusals closed as dead, stale events expired unsent, `stride webhook test`, and
//! the `serve --transport http` sender. The secret never appears in any output.

use crate::common::{Fixture, mcp::HttpMcp};
use anyhow::{Context, Result, ensure};
use garmin_stride::{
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
    let mut config = garmin_stride::config::Settings::load(&fixture.config)?;
    config.webhook.enabled = enabled;
    config.webhook.url = Some(url.into());
    config.webhook.timeout_seconds = 5;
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
        writeln!(file, "STRIDE_WEBHOOK_SECRET=\"{SECRET}\"")?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, format!("STRIDE_WEBHOOK_SECRET=\"{SECRET}\"\n"))?;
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
    for (section, mistake) in [
        ("webhook", "enable = true"),
        ("webhook", "secret = \"never-here\""),
        ("webhook", "url = \"http://receiver.example/hook\""),
        ("scheduler", "timezone = \"Riyadh\""),
        ("scheduler", "day_interval = 60"),
    ] {
        std::fs::write(&fixture.config, format!("{old}\n[{section}]\n{mistake}\n"))?;
        assert!(
            garmin_stride::config::Settings::load(&fixture.config).is_err(),
            "{section}: {mistake}"
        );
    }
    Ok(())
}
