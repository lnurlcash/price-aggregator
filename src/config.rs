//! Runtime configuration: environment variables plus `exchanges.json`.

use std::{collections::HashMap, env, net::SocketAddr, path::Path, time::Duration};

use serde::Deserialize;

use crate::exchanges::Exchange;

/// Built-in copy of `exchanges.json`, used when no file is found on disk.
const DEFAULT_EXCHANGES: &str = include_str!("../exchanges.json");

const DEFAULT_CURRENCIES: &[&str] = &["USD", "EUR", "CHF", "GBP", "CZK"];

#[derive(Debug, Clone)]
pub struct Settings {
    /// Upper-cased ISO 4217 codes, in output order.
    pub currencies: Vec<String>,
    pub fetch_interval: Duration,
    pub addr: SocketAddr,
    pub exchanges: ExchangesConfig,
}

impl Settings {
    /// Loads settings from the process environment (and `.env`, if present).
    pub fn from_env() -> Result<Self, String> {
        let currencies = env::var("CURRENCIES")
            .ok()
            .map(|v| parse_currencies(&v))
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| DEFAULT_CURRENCIES.iter().map(|s| s.to_string()).collect());

        let interval: u64 = env_parse("FETCH_INTERVAL_SECONDS", 60)?;
        if interval == 0 {
            return Err("FETCH_INTERVAL_SECONDS must be greater than 0".into());
        }

        let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into());
        let port: u16 = env_parse("PORT", 8000)?;
        let addr = format!("{host}:{port}")
            .parse()
            .or_else(|_| format!("[{host}]:{port}").parse())
            .map_err(|e| format!("invalid HOST/PORT {host}:{port}: {e}"))?;

        let path = env::var("EXCHANGES_FILE").unwrap_or_else(|_| "exchanges.json".into());
        let exchanges = ExchangesConfig::load(Path::new(&path))?;

        Ok(Self {
            currencies,
            fetch_interval: Duration::from_secs(interval),
            addr,
            exchanges,
        })
    }
}

fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> Result<T, String>
where
    T::Err: std::fmt::Display,
{
    match env::var(key) {
        Ok(v) if !v.trim().is_empty() => {
            v.trim().parse().map_err(|e| format!("invalid {key}: {e}"))
        }
        _ => Ok(default),
    }
}

pub fn parse_currencies(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in raw.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let c = c.to_ascii_uppercase();
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Mirrors the structure of `exchanges.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct ExchangesConfig {
    /// Default request timeout in seconds.
    #[serde(default = "default_timeout")]
    pub timeout: f64,
    #[serde(flatten)]
    pub exchanges: HashMap<String, ExchangeConfig>,
}

fn default_timeout() -> f64 {
    5.0
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExchangeConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: String,
    pub timeout: Option<f64>,
    /// Supported currency codes (Bitfinex, Bitstamp, Gemini; optional for Coinbase).
    pub currencies: Option<Vec<String>>,
    /// Currency code → exchange pair symbol (Binance, Coinmate).
    pub pairs: Option<HashMap<String, String>>,
    /// Currency code → result-key suffixes to try, in order (Kraken).
    pub suffixes: Option<HashMap<String, Vec<String>>>,
}

impl ExchangesConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::parse(&s).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(
                    "{} not found, using built-in exchange config",
                    path.display()
                );
                Self::parse(DEFAULT_EXCHANGES)
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        let mut cfg: Self = serde_json::from_str(s).map_err(|e| e.to_string())?;
        // Normalise: trailing slashes off URLs, currency codes upper-cased.
        for ex in cfg.exchanges.values_mut() {
            while ex.url.ends_with('/') {
                ex.url.pop();
            }
            if let Some(c) = ex.currencies.as_mut() {
                c.iter_mut().for_each(|c| c.make_ascii_uppercase());
            }
            if let Some(p) = ex.pairs.take() {
                ex.pairs = Some(
                    p.into_iter()
                        .map(|(k, v)| (k.to_ascii_uppercase(), v))
                        .collect(),
                );
            }
            if let Some(s) = ex.suffixes.take() {
                ex.suffixes = Some(
                    s.into_iter()
                        .map(|(k, v)| (k.to_ascii_uppercase(), v))
                        .collect(),
                );
            }
        }
        Ok(cfg)
    }

    /// The config for an exchange, or `None` if it is missing or disabled.
    pub fn get(&self, ex: Exchange) -> Option<&ExchangeConfig> {
        self.exchanges.get(ex.id()).filter(|c| c.enabled)
    }

    pub fn timeout(&self, ex: Exchange) -> Duration {
        let secs = self
            .exchanges
            .get(ex.id())
            .and_then(|c| c.timeout)
            .unwrap_or(self.timeout);
        Duration::from_secs_f64(secs.clamp(0.1, 300.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn currencies_are_trimmed_uppercased_and_deduped() {
        assert_eq!(
            parse_currencies(" usd, eur ,,USD,czk "),
            ["USD", "EUR", "CZK"]
        );
        assert!(parse_currencies(" , ").is_empty());
    }

    #[test]
    fn builtin_config_parses() {
        let cfg = ExchangesConfig::parse(DEFAULT_EXCHANGES).unwrap();
        for ex in Exchange::ALL {
            assert!(cfg.get(ex).is_some(), "{} missing", ex.id());
        }
        assert_eq!(cfg.timeout(Exchange::Coinbase), Duration::from_secs(8));
        assert_eq!(cfg.timeout, 5.0);
    }

    #[test]
    fn disabled_exchange_is_hidden() {
        let cfg = ExchangesConfig::parse(
            r#"{"timeout": 3, "kraken": {"enabled": false, "url": "https://x/"}}"#,
        )
        .unwrap();
        assert!(cfg.get(Exchange::Kraken).is_none());
        assert!(cfg.get(Exchange::Coinbase).is_none());
        assert_eq!(cfg.timeout(Exchange::Kraken), Duration::from_secs(3));
    }
}
