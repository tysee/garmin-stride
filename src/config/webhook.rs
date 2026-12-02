//! src/config/webhook.rs defines the optional outgoing webhook: where journal events are POSTed,
//! with what timeout, retry and age limits, and through which proxy and extra trust roots.
//! The signing secret is never configured here; it lives in each profile's private garmin.env.
//! Only how requests are signed is chosen here: Stride's own headers or a style a third-party
//! receiver already verifies (Standard Webhooks, Stripe, GitHub, or a plain bearer secret).

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How each request proves it comes from this server; every style uses the same secret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignatureStyle {
    /// `X-Stride-Signature: v1=<hex HMAC-SHA256 of "timestamp.body">` (v0.6.0 and later).
    #[default]
    Stride,
    /// `webhook-id`, `webhook-timestamp`, `webhook-signature: v1,<base64>` (standardwebhooks.com).
    StandardWebhooks,
    /// One header (`signature_header`): `t=<unix>,v1=<hex HMAC-SHA256 of "t.body">`.
    Stripe,
    /// `X-Hub-Signature-256: sha256=<hex HMAC-SHA256 of the body>`.
    Github,
    /// `Authorization: Bearer <secret>`, no HMAC.
    Bearer,
}
impl SignatureStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stride => "stride",
            Self::StandardWebhooks => "standard-webhooks",
            Self::Stripe => "stripe",
            Self::Github => "github",
            Self::Bearer => "bearer",
        }
    }
}

/// Default name of the single `stripe`-style signature header.
pub const DEFAULT_SIGNATURE_HEADER: &str = "Stripe-Signature";
/// Headers Stride sets itself or HTTP owns; a `stripe`-style header must not replace them.
const RESERVED_HEADERS: [&str; 9] = [
    "content-type",
    "content-length",
    "host",
    "connection",
    "transfer-encoding",
    "user-agent",
    "x-stride-event-id",
    "x-stride-event-type",
    "x-stride-timestamp",
];

/// Outgoing event delivery; every field has a default so older configurations keep loading.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct WebhookSettings {
    pub enabled: bool,
    /// HTTPS receiver URL; plain HTTP only to a literal loopback address. No credentials.
    pub url: Option<String>,
    pub timeout_seconds: u64,
    /// Attempts per event before it is closed as dead.
    pub max_attempts: u32,
    /// First retry delay; it doubles per attempt up to one hour, with 20% jitter.
    pub backoff_base_seconds: u64,
    /// Events older than this are closed as expired instead of sent.
    pub max_age_hours: u64,
    /// Explicit proxy without credentials; unset, HTTPS_PROXY/ALL_PROXY/NO_PROXY apply.
    pub proxy_url: Option<String>,
    /// Extra PEM trust roots for the receiver, relative to the configuration file.
    pub extra_ca_file: Option<PathBuf>,
    /// How requests are signed; `stride` keeps the v0.6.0 headers byte for byte.
    pub signature_style: SignatureStyle,
    /// Header name for `signature_style = "stripe"`; ignored by every other style.
    pub signature_header: String,
}
impl Default for WebhookSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            url: None,
            timeout_seconds: 10,
            max_attempts: 8,
            backoff_base_seconds: 30,
            max_age_hours: 24,
            proxy_url: None,
            extra_ca_file: None,
            signature_style: SignatureStyle::Stride,
            signature_header: DEFAULT_SIGNATURE_HEADER.into(),
        }
    }
}
impl WebhookSettings {
    /// The receiver URL, validated: https, or http to a literal loopback address.
    pub fn receiver(&self) -> Result<reqwest::Url> {
        let text = self
            .url
            .as_deref()
            .context("webhook.url is required to send events")?;
        let url = reqwest::Url::parse(text).context("invalid webhook.url")?;
        let loopback = url
            .host_str()
            .and_then(|s| s.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && loopback),
            "webhook.url must use https (plain http only to a literal loopback address)"
        );
        ensure!(
            url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none(),
            "webhook.url must not contain credentials or a fragment"
        );
        Ok(url)
    }
    pub(super) fn validate(&self) -> Result<()> {
        if self.enabled || self.url.is_some() {
            self.receiver()?;
        }
        ensure!(
            (1..=60).contains(&self.timeout_seconds),
            "webhook.timeout_seconds must be 1..=60"
        );
        ensure!(
            (1..=20).contains(&self.max_attempts),
            "webhook.max_attempts must be 1..=20"
        );
        ensure!(
            (1..=3600).contains(&self.backoff_base_seconds),
            "webhook.backoff_base_seconds must be 1..=3600"
        );
        ensure!(
            (1..=720).contains(&self.max_age_hours),
            "webhook.max_age_hours must be 1..=720"
        );
        if let Some(proxy) = &self.proxy_url {
            let url = reqwest::Url::parse(proxy).context("invalid webhook.proxy_url")?;
            ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path() == "/",
                "webhook.proxy_url must be http(s)://host[:port] without credentials, path or query"
            );
        }
        ensure!(
            self.extra_ca_file
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "webhook.extra_ca_file must not be empty"
        );
        let header = self.signature_header.as_str();
        ensure!(
            !header.is_empty()
                && reqwest::header::HeaderName::from_bytes(header.as_bytes()).is_ok()
                && !RESERVED_HEADERS.contains(&header.to_ascii_lowercase().as_str()),
            "webhook.signature_header must be a non-empty HTTP header name that Stride does not set itself"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_url(url: &str) -> WebhookSettings {
        WebhookSettings {
            enabled: true,
            url: Some(url.into()),
            ..WebhookSettings::default()
        }
    }

    #[test]
    fn receivers_must_be_https_or_loopback_http_without_credentials() {
        for good in [
            "https://hooks.example.test/stride",
            "https://hooks.example.test:8443/a?b=c",
            "http://127.0.0.1:9000/hook",
            "http://[::1]:9000/hook",
        ] {
            assert!(with_url(good).validate().is_ok(), "{good}");
        }
        for bad in [
            "http://hooks.example.test/stride",
            "http://localhost:9000/hook",
            "https://user:pass@hooks.example.test/",
            "https://hooks.example.test/#frag",
            "ftp://hooks.example.test/",
            "not a url",
        ] {
            assert!(with_url(bad).validate().is_err(), "{bad}");
        }
        // Enabled without a URL is an error; disabled without one is the default.
        assert!(
            WebhookSettings {
                enabled: true,
                ..WebhookSettings::default()
            }
            .validate()
            .is_err()
        );
        assert!(WebhookSettings::default().validate().is_ok());
    }

    #[test]
    fn limits_and_the_proxy_are_checked() {
        let base = WebhookSettings::default();
        for broken in [
            WebhookSettings {
                timeout_seconds: 0,
                ..base.clone()
            },
            WebhookSettings {
                max_attempts: 21,
                ..base.clone()
            },
            WebhookSettings {
                backoff_base_seconds: 0,
                ..base.clone()
            },
            WebhookSettings {
                max_age_hours: 721,
                ..base.clone()
            },
            WebhookSettings {
                proxy_url: Some("http://user:pw@proxy.example.test:3128".into()),
                ..base.clone()
            },
            WebhookSettings {
                proxy_url: Some("http://proxy.example.test:3128/path".into()),
                ..base.clone()
            },
            WebhookSettings {
                signature_style: SignatureStyle::Stripe,
                signature_header: String::new(),
                ..base.clone()
            },
            WebhookSettings {
                signature_header: "Stripe Signature".into(),
                ..base.clone()
            },
            WebhookSettings {
                signature_header: "X-Stride-Timestamp".into(),
                ..base.clone()
            },
        ] {
            assert!(broken.validate().is_err(), "{broken:?}");
        }
        assert!(
            WebhookSettings {
                proxy_url: Some("http://proxy.example.test:3128".into()),
                ..base
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn signature_styles_parse_in_kebab_case_and_default_to_stride() -> Result<()> {
        let default: WebhookSettings = toml::from_str("")?;
        assert_eq!(default.signature_style, SignatureStyle::Stride);
        assert_eq!(default.signature_header, "Stripe-Signature");
        for (text, style) in [
            ("stride", SignatureStyle::Stride),
            ("standard-webhooks", SignatureStyle::StandardWebhooks),
            ("stripe", SignatureStyle::Stripe),
            ("github", SignatureStyle::Github),
            ("bearer", SignatureStyle::Bearer),
        ] {
            let parsed: WebhookSettings = toml::from_str(&format!("signature_style = \"{text}\""))?;
            assert_eq!(parsed.signature_style, style);
            assert_eq!(style.as_str(), text);
        }
        assert!(toml::from_str::<WebhookSettings>("signature_style = \"svix\"").is_err());
        let custom: WebhookSettings = toml::from_str(
            "signature_style = \"stripe\"\nsignature_header = \"X-Receiver-Signature\"",
        )?;
        assert!(custom.validate().is_ok());
        Ok(())
    }
}
