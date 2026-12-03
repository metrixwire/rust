//! Configuration from the environment. Zero-config: the only thing a user must
//! supply is `METRIXWIRE_KEY`; without it the SDK stays disabled.

use std::time::Duration;

pub(crate) const DEFAULT_ENDPOINT: &str = "https://metrixwire.com/ingest";
pub(crate) const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
pub(crate) const SEND_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const MAX_BATCH: usize = 20;
pub(crate) const QUEUE_SIZE: usize = 2048;
pub(crate) const MAX_SPANS: usize = 2000;

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub api_key: String,
    pub endpoint: String,
    pub enabled: bool,
    /// `METRIXWIRE_ENVIRONMENT`: free-form label for where this app runs.
    pub environment: String,
    /// `METRIXWIRE_VISITOR=off` stops forwarding request context.
    pub visitor: bool,
}

impl Config {
    pub fn from_env() -> Config {
        let key = std::env::var("METRIXWIRE_KEY").unwrap_or_default().trim().to_string();
        let enabled = parse_bool(std::env::var("METRIXWIRE_ENABLED").ok().as_deref(), true) && !key.is_empty();
        Config {
            api_key: key,
            endpoint: normalize_endpoint(std::env::var("METRIXWIRE_ENDPOINT").ok().as_deref()),
            enabled,
            environment: std::env::var("METRIXWIRE_ENVIRONMENT")
                .unwrap_or_default()
                .trim()
                .chars()
                .take(64)
                .collect(),
            visitor: parse_bool(std::env::var("METRIXWIRE_VISITOR").ok().as_deref(), true),
        }
    }
}

/// Accept either a base URL or a full `/ingest` URL.
pub(crate) fn normalize_endpoint(raw: Option<&str>) -> String {
    let mut url = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_ENDPOINT)
        .to_string();
    while url.ends_with('/') {
        url.pop();
    }
    if !url.ends_with("/ingest") {
        url.push_str("/ingest");
    }
    url
}

pub(crate) fn parse_bool(v: Option<&str>, default: bool) -> bool {
    match v.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("true" | "1" | "yes" | "on") => true,
        Some("false" | "0" | "no" | "off") => false,
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints() {
        assert_eq!(normalize_endpoint(None), DEFAULT_ENDPOINT);
        assert_eq!(
            normalize_endpoint(Some("http://localhost:3000")),
            "http://localhost:3000/ingest"
        );
        assert_eq!(normalize_endpoint(Some(" http://x/ingest/ ")), "http://x/ingest");
    }

    #[test]
    fn bools() {
        assert!(parse_bool(None, true));
        assert!(!parse_bool(Some("off"), true));
        assert!(parse_bool(Some("Yes"), false));
    }
}
