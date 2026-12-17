//! src/interface/webhook.rs delivers journal events to the configured receiver: a signed HTTPS
//! POST per event from its own thread in `serve --transport http` (never the Garmin slot), with
//! retries, expiry and dead-lettering recorded in the journal. `stride webhook test` sends a
//! signed ping; `stride doctor` probes the receiver's host. Requests carry the configured
//! `signature_style`. The secret is read only from each profile's garmin.env and never appears
//! in output, logs or errors.

use super::output::Output;
use crate::{
    access::AccessService,
    config::{Settings, WebhookSettings},
    events::{EventState, SqliteEvents},
    secrets::Secrets,
    webhook::{SECRET_KEY, Signer, Verdict, valid_secret, verdict},
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use clap::Subcommand;
use reqwest::blocking::Client;
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

/// How often the sender looks for due events.
const POLL_SECONDS: u64 = 10;
/// Events sent per profile per pass, so one busy profile cannot starve the others.
const BATCH: usize = 20;

#[derive(Subcommand)]
pub(super) enum WebhookCommand {
    /// Send a signed `ping` to webhook.url with this profile's secret and show the answer.
    Test {
        /// Profile name put in the ping body.
        #[arg(long, default_value = "local")]
        profile: String,
    },
    /// Send this profile's due events once (the server does this by itself every 10 seconds).
    Deliver {
        /// Profile name put in each event body.
        #[arg(long, default_value = "local")]
        profile: String,
        /// Pretend the pass runs at this RFC 3339 instant (tests and replays).
        #[arg(long, hide = true)]
        at: Option<DateTime<Utc>>,
    },
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The receiver client: bounded timeouts, no redirects or retries, its own proxy and roots.
fn client(settings: &WebhookSettings) -> Result<Client> {
    let timeout = std::time::Duration::from_secs(settings.timeout_seconds);
    let mut builder = Client::builder()
        .connect_timeout(timeout)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ));
    if let Some(proxy) = &settings.proxy_url {
        builder = builder
            .proxy(reqwest::Proxy::all(proxy.as_str()).context("configuring webhook.proxy_url")?);
    }
    if let Some(path) = &settings.extra_ca_file {
        let pem = std::fs::read(path).context("reading webhook.extra_ca_file")?;
        let roots = reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|_| anyhow::anyhow!("webhook.extra_ca_file must contain PEM certificates"))?;
        ensure!(
            !roots.is_empty(),
            "webhook.extra_ca_file contains no certificates"
        );
        builder = builder.tls_certs_merge(roots);
    }
    builder.build().context("creating the webhook HTTP client")
}

/// The profile's signing secret from its garmin.env only; `None` when absent or too short.
fn secret(database: &Path) -> Result<Option<String>> {
    let path = crate::secrets::profile_key_path(database)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(Secrets::from_file(&path)?
        .optional(SECRET_KEY)
        .filter(|s| valid_secret(s))
        .map(str::to_owned))
}

/// The profile's signer for the configured style; `None` when it has no usable secret.
fn signer(settings: &Settings) -> Result<Option<Signer>> {
    secret(&settings.database.path)?
        .map(|secret| {
            Signer::new(
                settings.webhook.signature_style,
                &settings.webhook.signature_header,
                &secret,
            )
        })
        .transpose()
}

/// One attempt's answer: an HTTP status, or the kind of network failure (never the URL).
struct Answer {
    status: Option<u16>,
    retry_after: Option<u64>,
    failure: Option<&'static str>,
}
impl Answer {
    /// A fixed code for logs: why this attempt was not delivered, `None` for a 2xx answer.
    fn code(&self) -> Option<&'static str> {
        match self.status {
            Some(200..=299) => None,
            Some(408) => Some("timeout"),
            Some(429) => Some("rate_limited"),
            Some(500..=599) => Some("server_error"),
            Some(_) => Some("rejected"),
            None => Some(match self.failure {
                Some("timed out") => "timeout",
                Some("connection failed") => "connect",
                Some("invalid header value") => "invalid_header",
                _ => "request",
            }),
        }
    }
}

fn post(
    client: &Client,
    url: &reqwest::Url,
    signer: &Signer,
    event_id: &str,
    kind: &str,
    body: Vec<u8>,
) -> Answer {
    let timestamp = Utc::now().timestamp();
    let mut request = client
        .post(url.clone())
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    for (name, value) in signer.headers(event_id, kind, timestamp, &body) {
        // Names were validated with the configuration; a bearer secret is kept out of debug output.
        let Ok(mut value) = reqwest::header::HeaderValue::from_str(&value) else {
            return Answer {
                status: None,
                retry_after: None,
                failure: Some("invalid header value"),
            };
        };
        value.set_sensitive(name.eq_ignore_ascii_case("authorization"));
        request = request.header(name, value);
    }
    let request = request.body(body);
    match request.send() {
        Ok(response) => Answer {
            status: Some(response.status().as_u16()),
            retry_after: response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    v.trim().parse::<u64>().ok().or_else(|| {
                        DateTime::parse_from_rfc2822(v.trim())
                            .ok()
                            .map(|at| (at.timestamp() - Utc::now().timestamp()).max(0) as u64)
                    })
                }),
            failure: None,
        },
        Err(error) => Answer {
            status: None,
            retry_after: None,
            failure: Some(if error.is_timeout() {
                "timed out"
            } else if error.is_connect() {
                "connection failed"
            } else {
                "request failed"
            }),
        },
    }
}

/// Send every due event of one profile once; returns how many were delivered.
pub(super) fn deliver_due(
    settings: &Settings,
    profile: &str,
    client: &Client,
    now: DateTime<Utc>,
    stop: &dyn Fn() -> bool,
) -> Result<usize> {
    let webhook = &settings.webhook;
    let url = webhook.receiver()?;
    let Some(signer) = signer(settings)? else {
        return Ok(0);
    };
    crate::history::SqliteHistory::open(settings.database.clone())?;
    let events = SqliteEvents::attach(settings.database.clone());
    let oldest = now - Duration::hours(i64::try_from(webhook.max_age_hours)?);
    // `now` plus the real time this pass has taken, so a replayed pass stays consistent.
    let started = Utc::now();
    let clock = || now + (Utc::now() - started);
    let mut delivered = 0;
    for event in events.due(&stamp(now), BATCH)? {
        if stop() {
            break;
        }
        let too_old = DateTime::parse_from_rfc3339(&event.occurred_at)
            .map(|at| at.with_timezone(&Utc) < oldest)
            .unwrap_or(true);
        if too_old {
            events.close(event.seq, EventState::Expired, None, false)?;
            tracing::warn!(
                user = %profile,
                seq = event.seq,
                attempt = event.attempts,
                "webhook event expired unsent"
            );
            continue;
        }
        let body = crate::webhook::body(&event, profile)?;
        let sent = std::time::Instant::now();
        let answer = post(
            client,
            &url,
            &signer,
            &event.event_id,
            event.kind.as_str(),
            body,
        );
        let duration_ms = super::log_fields::elapsed_ms(sent);
        let event_age_s = DateTime::parse_from_rfc3339(&event.occurred_at)
            .ok()
            .map(|at| (clock() - at.with_timezone(&Utc)).num_seconds());
        let attempts = event.attempts.saturating_add(1);
        let jitter = {
            use ring::rand::SecureRandom;
            let mut bytes = [0u8; 4];
            match ring::rand::SystemRandom::new().fill(&mut bytes) {
                Ok(()) => f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX) * 2.0 - 1.0,
                Err(_) => 0.0,
            }
        };
        match verdict(
            answer.status,
            attempts,
            webhook.max_attempts,
            webhook.backoff_base_seconds,
            answer.retry_after,
            jitter,
        ) {
            Verdict::Delivered => {
                events.delivered(event.seq, answer.status.unwrap_or(200), &stamp(clock()))?;
                delivered += 1;
                tracing::info!(
                    user = %profile,
                    seq = event.seq,
                    status = answer.status,
                    attempt = attempts,
                    duration_ms,
                    event_age_s,
                    "webhook delivered"
                );
            }
            Verdict::Retry(seconds) => {
                let next = clock() + Duration::seconds(i64::try_from(seconds)?);
                events.retry_later(event.seq, answer.status, &stamp(next))?;
                tracing::warn!(
                    user = %profile,
                    seq = event.seq,
                    status = answer.status,
                    failure = answer.code(),
                    attempt = attempts,
                    retry_in_s = seconds,
                    duration_ms,
                    event_age_s,
                    "webhook delivery will be retried"
                );
            }
            Verdict::Dead => {
                events.close(event.seq, EventState::Dead, answer.status, true)?;
                tracing::warn!(
                    user = %profile,
                    seq = event.seq,
                    status = answer.status,
                    failure = answer.code(),
                    attempt = attempts,
                    duration_ms,
                    event_age_s,
                    "webhook event closed as dead"
                );
            }
        }
    }
    Ok(delivered)
}

/// The sender thread of `serve --transport http`.
pub(super) struct Sender {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Sender {
    /// Start only when `[webhook] enabled`; profiles without a secret are skipped.
    pub(super) fn start(settings: &Settings, access: AccessService) -> Result<Option<Self>> {
        if !settings.webhook.enabled {
            return Ok(None);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let settings = settings.clone();
        // The blocking client owns a runtime, so it is built and dropped on its own thread.
        let (ready, started) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("stride-webhook".into())
            .spawn(move || {
                let client = match client(&settings.webhook) {
                    Ok(client) => {
                        let _ = ready.send(Ok(()));
                        client
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                while !flag.load(Ordering::SeqCst) {
                    match access.users() {
                        Ok(users) => {
                            for user in users.iter().filter(|u| u.enabled) {
                                let profile = super::scheduler::profile_settings(&settings, user);
                                if let Err(error) = deliver_due(
                                    &profile,
                                    &user.name,
                                    &client,
                                    Utc::now(),
                                    &|| flag.load(Ordering::SeqCst),
                                ) {
                                    tracing::warn!(
                                        user = %user.name,
                                        failure = if super::log_fields::is_storage(&error) { "storage" } else { "other" },
                                        error_kind = %super::log_fields::error_kind(&error),
                                        "webhook delivery pass failed"
                                    );
                                }
                            }
                        }
                        Err(_) => {
                            tracing::error!("access registry unavailable to the webhook sender")
                        }
                    }
                    std::thread::park_timeout(std::time::Duration::from_secs(POLL_SECONDS));
                }
            })
            .context("starting the webhook sender")?;
        started
            .recv()
            .context("the webhook sender stopped while starting")??;
        tracing::info!("webhook sender started");
        Ok(Some(Self {
            stop,
            thread: Some(thread),
        }))
    }
    pub(super) fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            if thread.join().is_err() {
                tracing::error!("webhook sender stopped abnormally");
            }
        }
    }
}

/// `stride doctor`: whether the receiver's host answers over the configured path, no secret sent.
pub(super) fn probe(settings: &Settings) -> Option<(String, Result<u16, String>)> {
    let url = settings.webhook.url.as_ref()?;
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "invalid URL".into());
    let outcome = (|| -> Result<u16, String> {
        let url = settings.webhook.receiver().map_err(|e| e.to_string())?;
        let client = client(&settings.webhook).map_err(|e| e.to_string())?;
        let mut origin = url;
        origin.set_path("/");
        origin.set_query(None);
        client
            .get(origin)
            .send()
            .map(|r| r.status().as_u16())
            .map_err(|e| {
                if e.is_timeout() {
                    "timed out".into()
                } else if e.is_connect() {
                    "connection failed (DNS, proxy, TLS or refused)".into()
                } else {
                    "request failed".into()
                }
            })
    })();
    Some((host, outcome))
}

fn profile_name(profile: &str) -> Result<()> {
    crate::access::validate_name(profile)
        .map_err(|_| anyhow::anyhow!("--profile must be 1..=64 ASCII letters, digits, '_' or '-'"))
}

pub(super) fn run(action: WebhookCommand, settings: &Settings, output: Output<'_>) -> Result<()> {
    match action {
        WebhookCommand::Deliver { profile, at } => {
            profile_name(&profile)?;
            ensure!(
                signer(settings)?.is_some(),
                "STRIDE_WEBHOOK_SECRET (at least 16 characters) is missing from garmin.env beside the database"
            );
            let client = client(&settings.webhook)?;
            let delivered = deliver_due(
                settings,
                &profile,
                &client,
                at.unwrap_or_else(Utc::now),
                &|| false,
            )?;
            output.message(
                &json!({"delivered": delivered}),
                &format!("Webhook events delivered: {delivered}."),
            )
        }
        WebhookCommand::Test { profile } => {
            profile_name(&profile)?;
            let url = settings.webhook.receiver()?;
            let signer = signer(settings)?.context(
                "STRIDE_WEBHOOK_SECRET (at least 16 characters) is missing from garmin.env beside the database",
            )?;
            let style = settings.webhook.signature_style.as_str();
            let event_id = {
                use ring::rand::SecureRandom;
                let mut bytes = [0u8; 16];
                ring::rand::SystemRandom::new()
                    .fill(&mut bytes)
                    .map_err(|_| anyhow::anyhow!("system random generator unavailable"))?;
                bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
            };
            let body = crate::webhook::ping(&event_id, &stamp(Utc::now()), &profile)?;
            let answer = post(
                &client(&settings.webhook)?,
                &url,
                &signer,
                &event_id,
                "ping",
                body,
            );
            let delivered = answer.status.is_some_and(|s| (200..300).contains(&s));
            let host = url.host_str().unwrap_or_default().to_owned();
            let text = match (answer.status, answer.failure) {
                (Some(status), _) if delivered => {
                    format!("Webhook ping ({style} signature) delivered to {host}: HTTP {status}.")
                }
                (Some(status), _) => format!(
                    "Webhook ping ({style} signature) refused by {host}: HTTP {status}. Check the receiver's secret, signature style and path."
                ),
                (None, failure) => format!(
                    "Webhook ping to {host} failed: {}. Check webhook.url and the network path.",
                    failure.unwrap_or("request failed")
                ),
            };
            output.message(
                &json!({"delivered":delivered,"host":host,"http_status":answer.status,"failure":answer.failure,"event_id":event_id,"signature_style":style}),
                &text,
            )?;
            ensure!(delivered, "webhook ping was not accepted");
            Ok(())
        }
    }
}
