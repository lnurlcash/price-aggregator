//! Exchange definitions, HTTP fetchers, and response parsers.
//!
//! Parsers are pure functions over the response body so they can be unit-tested
//! without a network.

use std::{sync::Arc, time::Duration};

use futures_util::future::join_all;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::sync::Semaphore;
use tracing::warn;

use crate::config::{ExchangeConfig, ExchangesConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exchange {
    Coinbase,
    Kraken,
    Bitfinex,
    Bitstamp,
    Binance,
    Coinmate,
    Gemini,
}

pub const N_EXCHANGES: usize = Exchange::ALL.len();

/// One price slot per exchange, indexed by `Exchange as usize`.
pub type Prices = [Option<f64>; N_EXCHANGES];

impl Exchange {
    pub const ALL: [Exchange; 7] = [
        Exchange::Coinbase,
        Exchange::Kraken,
        Exchange::Bitfinex,
        Exchange::Bitstamp,
        Exchange::Binance,
        Exchange::Coinmate,
        Exchange::Gemini,
    ];

    /// JSON key and `exchanges.json` key.
    pub const fn id(self) -> &'static str {
        match self {
            Exchange::Coinbase => "coinbase",
            Exchange::Kraken => "kraken",
            Exchange::Bitfinex => "bitfinex",
            Exchange::Bitstamp => "bitstamp",
            Exchange::Binance => "binance",
            Exchange::Coinmate => "coinmate",
            Exchange::Gemini => "gemini",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Exchange::Coinbase => "Coinbase",
            Exchange::Kraken => "Kraken",
            Exchange::Bitfinex => "Bitfinex",
            Exchange::Bitstamp => "Bitstamp",
            Exchange::Binance => "Binance",
            Exchange::Coinmate => "Coinmate",
            Exchange::Gemini => "Gemini",
        }
    }
}

/// Accepts a JSON number or numeric string; rejects non-finite and non-positive values
/// so a bad tick can never poison the median or cause a divide-by-zero on conversion.
fn num(v: &Value) -> Option<f64> {
    let f = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    (f.is_finite() && f > 0.0).then_some(f)
}

fn json(body: &[u8]) -> Option<Value> {
    serde_json::from_slice(body).ok()
}

// ── Parsers ────────────────────────────────────────────────────────────────

/// `GET /products/BTC-{CUR}/ticker` → `{"price": "95230.50", ...}`
pub fn parse_coinbase(body: &[u8]) -> Option<f64> {
    num(json(body)?.get("price")?)
}

/// `GET /0/public/Ticker?pair=XBTUSD,...` → `{"error": [], "result": {"XXBTZUSD": {"c": ["95230.5", "0.1"]}}}`
///
/// For each requested currency the configured suffixes are tried in order against
/// every result key containing `XBT`; the first key match decides the outcome.
pub fn parse_kraken(body: &[u8], wanted: &[&[String]]) -> Vec<Option<f64>> {
    let mut out = vec![None; wanted.len()];
    let Some(v) = json(body) else { return out };
    if v.get("error")
        .and_then(Value::as_array)
        .is_some_and(|e| !e.is_empty())
    {
        return out;
    }
    let Some(result) = v.get("result").and_then(Value::as_object) else {
        return out;
    };
    for (slot, suffixes) in out.iter_mut().zip(wanted) {
        *slot = suffixes
            .iter()
            .find_map(|suffix| {
                result
                    .iter()
                    .find(|(k, _)| k.contains("XBT") && k.ends_with(suffix.as_str()))
                    .map(|(_, val)| val.get("c").and_then(|c| c.get(0)).and_then(num))
            })
            .flatten();
    }
    out
}

/// `GET /v2/tickers?symbols=tBTCUSD,...` → `[["tBTCUSD", bid, ..., LAST_PRICE@7, ...], ...]`
pub fn parse_bitfinex(body: &[u8], symbols: &[String]) -> Vec<Option<f64>> {
    let mut out = vec![None; symbols.len()];
    let Some(Value::Array(rows)) = json(body) else {
        return out;
    };
    for row in &rows {
        let Some(sym) = row.get(0).and_then(Value::as_str) else {
            continue;
        };
        if let Some(i) = symbols.iter().position(|s| s == sym) {
            out[i] = row.get(7).and_then(num);
        }
    }
    out
}

/// `GET /api/v2/ticker/btcusd/` → `{"last": "95229", ...}` (unknown pairs return a list)
pub fn parse_bitstamp(body: &[u8]) -> Option<f64> {
    num(json(body)?.as_object()?.get("last")?)
}

/// `GET /api/v3/ticker/price?symbols=[...]` → `[{"symbol": "BTCUSDT", "price": "95232.00"}, ...]`
pub fn parse_binance(body: &[u8], symbols: &[&str]) -> Vec<Option<f64>> {
    let mut out = vec![None; symbols.len()];
    let Some(Value::Array(items)) = json(body) else {
        return out;
    };
    for item in &items {
        let Some(sym) = item.get("symbol").and_then(Value::as_str) else {
            continue;
        };
        if let Some(i) = symbols.iter().position(|s| *s == sym) {
            out[i] = item.get("price").and_then(num);
        }
    }
    out
}

/// `GET /api/ticker?currencyPair=BTC_CZK` → `{"error": false, "data": {"last": 2849500.0}}`
pub fn parse_coinmate(body: &[u8]) -> Result<f64, String> {
    let v = json(body).ok_or("invalid JSON")?;
    if v.get("error").is_some_and(truthy) {
        let msg = v
            .get("errorMessage")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(msg.to_string());
    }
    v.get("data")
        .and_then(|d| d.get("last"))
        .and_then(num)
        .ok_or_else(|| "missing data.last".to_string())
}

/// `GET /v1/pubticker/btcusd` → `{"last": "95230.00", ...}`
pub fn parse_gemini(body: &[u8]) -> Option<f64> {
    num(json(body)?.get("last")?)
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

// ── Fetching ───────────────────────────────────────────────────────────────

#[derive(Debug)]
enum FetchError {
    Timeout,
    Status(StatusCode, String),
    Other(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Timeout => f.write_str("timed out"),
            FetchError::Status(s, body) if body.is_empty() => write!(f, "HTTP {s}"),
            FetchError::Status(s, body) => write!(f, "HTTP {s} — {body}"),
            FetchError::Other(e) => f.write_str(e),
        }
    }
}

impl From<reqwest::Error> for FetchError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            FetchError::Timeout
        } else {
            // Include the source chain (e.g. DNS / TLS / connection refused details).
            let mut msg = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(s) = src {
                msg.push_str(": ");
                msg.push_str(&s.to_string());
                src = s.source();
            }
            FetchError::Other(msg)
        }
    }
}

pub struct Fetcher {
    client: Client,
    cfg: ExchangesConfig,
    currencies: Arc<[String]>,
    /// Coinbase rate-limits public endpoints per IP; cap in-flight requests.
    coinbase_permits: Semaphore,
}

pub const USER_AGENT: &str = concat!(
    "lnurlcash-price-aggregator/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/lnurlcash)"
);

impl Fetcher {
    pub fn new(cfg: ExchangesConfig, currencies: Arc<[String]>) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .build()?;
        Ok(Self {
            client,
            cfg,
            currencies,
            coinbase_permits: Semaphore::new(3),
        })
    }

    /// Fetches every enabled exchange concurrently. Returns one `Prices` row per
    /// configured currency; `None` = unlisted pair or failed fetch.
    pub async fn fetch_all(&self) -> Vec<Prices> {
        let (cb, kr, bf, bs, bn, cm, gm) = tokio::join!(
            self.coinbase(),
            self.kraken(),
            self.bitfinex(),
            self.bitstamp(),
            self.binance(),
            self.coinmate(),
            self.gemini(),
        );
        // Order must match `Exchange::ALL`.
        let cols = [cb, kr, bf, bs, bn, cm, gm];
        (0..self.currencies.len())
            .map(|i| std::array::from_fn(|e| cols[e][i]))
            .collect()
    }

    async fn get(
        &self,
        ex: Exchange,
        url: &str,
        query: &[(&str, &str)],
    ) -> Result<bytes::Bytes, FetchError> {
        let mut req = self.client.get(url).timeout(self.cfg.timeout(ex));
        if !query.is_empty() {
            req = req.query(query);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.bytes().await?;
        if !status.is_success() {
            let snippet: String = String::from_utf8_lossy(&body).chars().take(120).collect();
            return Err(FetchError::Status(status, snippet.trim().to_string()));
        }
        Ok(body)
    }

    fn empty(&self) -> Vec<Option<f64>> {
        vec![None; self.currencies.len()]
    }

    /// Currencies to request: those listed in the exchange's `currencies`, or all if unset.
    fn listed<'a>(&'a self, cfg: &'a ExchangeConfig) -> impl Iterator<Item = (usize, &'a str)> {
        self.currencies
            .iter()
            .enumerate()
            .filter_map(move |(i, c)| {
                let ok = cfg.currencies.as_ref().is_none_or(|l| l.contains(c));
                ok.then_some((i, c.as_str()))
            })
    }

    /// Runs `f` for each listed currency concurrently and scatters results.
    async fn per_currency<'a, F, Fut>(
        &'a self,
        items: Vec<(usize, String)>,
        f: F,
    ) -> Vec<Option<f64>>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Option<f64>> + 'a,
    {
        let mut out = self.empty();
        let results = join_all(items.iter().map(|(_, arg)| f(arg.clone()))).await;
        for ((i, _), price) in items.into_iter().zip(results) {
            out[i] = price;
        }
        out
    }

    async fn coinbase(&self) -> Vec<Option<f64>> {
        let Some(cfg) = self.cfg.get(Exchange::Coinbase) else {
            return self.empty();
        };
        let items = self.listed(cfg).map(|(i, c)| (i, c.to_string())).collect();
        self.per_currency(items, |cur| async move {
            let _permit = self.coinbase_permits.acquire().await.ok()?;
            let url = format!("{}/products/BTC-{cur}/ticker", cfg.url);
            match self.get(Exchange::Coinbase, &url, &[]).await {
                Ok(body) => warn_none(parse_coinbase(&body), "Coinbase", &cur),
                // 404 = pair not listed; not worth a log line every cycle.
                Err(FetchError::Status(StatusCode::NOT_FOUND, _)) => None,
                Err(e) => {
                    warn!("Coinbase BTC-{cur}: {e}");
                    None
                }
            }
        })
        .await
    }

    async fn kraken(&self) -> Vec<Option<f64>> {
        let mut out = self.empty();
        let Some(cfg) = self.cfg.get(Exchange::Kraken) else {
            return out;
        };
        let Some(suffixes) = cfg.suffixes.as_ref() else {
            return out;
        };
        let supported: Vec<(usize, &[String])> = self
            .currencies
            .iter()
            .enumerate()
            .filter_map(|(i, c)| suffixes.get(c).map(|s| (i, s.as_slice())))
            .collect();
        if supported.is_empty() {
            return out;
        }
        let pairs = supported
            .iter()
            .map(|(i, _)| format!("XBT{}", self.currencies[*i]))
            .collect::<Vec<_>>()
            .join(",");
        let url = format!("{}/0/public/Ticker", cfg.url);
        match self.get(Exchange::Kraken, &url, &[("pair", &pairs)]).await {
            Ok(body) => {
                let wanted: Vec<&[String]> = supported.iter().map(|(_, s)| *s).collect();
                for ((i, _), p) in supported.iter().zip(parse_kraken(&body, &wanted)) {
                    out[*i] = p;
                }
            }
            Err(e) => warn!("Kraken: {e}"),
        }
        out
    }

    async fn bitfinex(&self) -> Vec<Option<f64>> {
        let mut out = self.empty();
        let Some(cfg) = self.cfg.get(Exchange::Bitfinex) else {
            return out;
        };
        let supported: Vec<(usize, String)> = self
            .listed(cfg)
            .map(|(i, c)| (i, format!("tBTC{c}")))
            .collect();
        if supported.is_empty() {
            return out;
        }
        let symbols: Vec<String> = supported.iter().map(|(_, s)| s.clone()).collect();
        let url = format!("{}/v2/tickers", cfg.url);
        match self
            .get(Exchange::Bitfinex, &url, &[("symbols", &symbols.join(","))])
            .await
        {
            Ok(body) => {
                for ((i, _), p) in supported.iter().zip(parse_bitfinex(&body, &symbols)) {
                    out[*i] = p;
                }
            }
            Err(e) => warn!("Bitfinex: {e}"),
        }
        out
    }

    async fn bitstamp(&self) -> Vec<Option<f64>> {
        let Some(cfg) = self.cfg.get(Exchange::Bitstamp) else {
            return self.empty();
        };
        let items = self.listed(cfg).map(|(i, c)| (i, c.to_string())).collect();
        self.per_currency(items, |cur| async move {
            let url = format!("{}/api/v2/ticker/btc{}/", cfg.url, cur.to_ascii_lowercase());
            match self.get(Exchange::Bitstamp, &url, &[]).await {
                Ok(body) => warn_none(parse_bitstamp(&body), "Bitstamp", &cur),
                Err(e) => {
                    warn!("Bitstamp BTC-{cur}: {e}");
                    None
                }
            }
        })
        .await
    }

    async fn binance(&self) -> Vec<Option<f64>> {
        let mut out = self.empty();
        let Some(cfg) = self.cfg.get(Exchange::Binance) else {
            return out;
        };
        let Some(pair_map) = cfg.pairs.as_ref() else {
            return out;
        };
        let supported: Vec<(usize, &str)> = self
            .currencies
            .iter()
            .enumerate()
            .filter_map(|(i, c)| pair_map.get(c).map(|p| (i, p.as_str())))
            .collect();
        if supported.is_empty() {
            return out;
        }
        let symbols: Vec<&str> = supported.iter().map(|(_, s)| *s).collect();
        let param = serde_json::to_string(&symbols).unwrap_or_default();
        let url = format!("{}/api/v3/ticker/price", cfg.url);
        match self
            .get(Exchange::Binance, &url, &[("symbols", &param)])
            .await
        {
            Ok(body) => {
                for ((i, _), p) in supported.iter().zip(parse_binance(&body, &symbols)) {
                    out[*i] = p;
                }
            }
            Err(e) => warn!("Binance: {e}"),
        }
        out
    }

    async fn coinmate(&self) -> Vec<Option<f64>> {
        let Some(cfg) = self.cfg.get(Exchange::Coinmate) else {
            return self.empty();
        };
        let Some(pair_map) = cfg.pairs.as_ref() else {
            return self.empty();
        };
        let items = self
            .currencies
            .iter()
            .enumerate()
            .filter_map(|(i, c)| pair_map.get(c).map(|p| (i, p.clone())))
            .collect();
        self.per_currency(items, |pair| async move {
            let url = format!("{}/api/ticker", cfg.url);
            match self
                .get(Exchange::Coinmate, &url, &[("currencyPair", &pair)])
                .await
            {
                Ok(body) => parse_coinmate(&body)
                    .inspect_err(|e| warn!("Coinmate {pair}: {e}"))
                    .ok(),
                Err(e) => {
                    warn!("Coinmate {pair}: {e}");
                    None
                }
            }
        })
        .await
    }

    async fn gemini(&self) -> Vec<Option<f64>> {
        let Some(cfg) = self.cfg.get(Exchange::Gemini) else {
            return self.empty();
        };
        let items = self.listed(cfg).map(|(i, c)| (i, c.to_string())).collect();
        self.per_currency(items, |cur| async move {
            let url = format!("{}/v1/pubticker/btc{}", cfg.url, cur.to_ascii_lowercase());
            match self.get(Exchange::Gemini, &url, &[]).await {
                Ok(body) => warn_none(parse_gemini(&body), "Gemini", &cur),
                Err(e) => {
                    warn!("Gemini BTC-{cur}: {e}");
                    None
                }
            }
        })
        .await
    }
}

fn warn_none(p: Option<f64>, exchange: &str, cur: &str) -> Option<f64> {
    if p.is_none() {
        warn!("{exchange} BTC-{cur}: unexpected response body");
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn num_accepts_strings_and_numbers_but_not_garbage() {
        assert_eq!(num(&serde_json::json!("95230.50")), Some(95230.5));
        assert_eq!(num(&serde_json::json!(42)), Some(42.0));
        assert_eq!(num(&serde_json::json!("nan")), None);
        assert_eq!(num(&serde_json::json!("0")), None);
        assert_eq!(num(&serde_json::json!(-1.0)), None);
        assert_eq!(num(&serde_json::json!(null)), None);
    }

    #[test]
    fn coinbase() {
        assert_eq!(
            parse_coinbase(br#"{"price":"95230.50","size":"1"}"#),
            Some(95230.5)
        );
        assert_eq!(parse_coinbase(br#"{"message":"NotFound"}"#), None);
        assert_eq!(parse_coinbase(b"<html>"), None);
    }

    #[test]
    fn kraken_matches_suffixes_in_order() {
        let body = br#"{"error":[],"result":{
            "XXBTZUSD":{"c":["95228.0","0.1"]},
            "XXBTZEUR":{"c":["88095.5","0.2"]},
            "XBTCHF":{"c":["85000","0.3"]}}}"#;
        let usd = s(&["ZUSD", "USD"]);
        let eur = s(&["ZEUR", "EUR"]);
        let chf = s(&["CHF"]);
        let gbp = s(&["ZGBP", "GBP"]);
        let got = parse_kraken(body, &[&usd, &eur, &chf, &gbp]);
        assert_eq!(got, [Some(95228.0), Some(88095.5), Some(85000.0), None]);
    }

    #[test]
    fn kraken_error_yields_nothing() {
        let usd = s(&["ZUSD"]);
        let body = br#"{"error":["EQuery:Unknown asset pair"],"result":{"XXBTZUSD":{"c":["1"]}}}"#;
        assert_eq!(parse_kraken(body, &[&usd]), [None]);
    }

    #[test]
    fn kraken_first_matching_key_decides_even_if_malformed() {
        let usd = s(&["ZUSD", "USD"]);
        let body = br#"{"error":[],"result":{"XXBTZUSD":{"c":[]},"XBTUSD":{"c":["5"]}}}"#;
        assert_eq!(parse_kraken(body, &[&usd]), [None]);
    }

    #[test]
    fn bitfinex() {
        let body = br#"[["tBTCUSD",1,2,3,4,5,6,95231.2,8,9,10],["tBTCEUR",1,2,3,4,5,6,88102,8,9,10],["tBTCGBP",1]]"#;
        let syms = s(&["tBTCUSD", "tBTCEUR", "tBTCCHF", "tBTCGBP"]);
        assert_eq!(
            parse_bitfinex(body, &syms),
            [Some(95231.2), Some(88102.0), None, None]
        );
        assert_eq!(
            parse_bitfinex(br#"["error",10020,"symbol: invalid"]"#, &syms),
            [None; 4]
        );
    }

    #[test]
    fn bitstamp() {
        assert_eq!(
            parse_bitstamp(br#"{"last":"95229","high":"1"}"#),
            Some(95229.0)
        );
        assert_eq!(parse_bitstamp(b"[]"), None);
    }

    #[test]
    fn binance() {
        let body =
            br#"[{"symbol":"BTCEUR","price":"88103.00"},{"symbol":"BTCUSDT","price":"95232.00"}]"#;
        assert_eq!(
            parse_binance(body, &["BTCUSDT", "BTCEUR"]),
            [Some(95232.0), Some(88103.0)]
        );
        assert_eq!(
            parse_binance(br#"{"code":-1121,"msg":"Invalid symbol."}"#, &["X"]),
            [None]
        );
    }

    #[test]
    fn coinmate() {
        let ok = br#"{"error":false,"errorMessage":null,"data":{"last":2849500.0}}"#;
        assert_eq!(parse_coinmate(ok), Ok(2849500.0));
        let err = br#"{"error":true,"errorMessage":"Invalid pair","data":null}"#;
        assert_eq!(parse_coinmate(err), Err("Invalid pair".into()));
    }

    #[test]
    fn gemini() {
        assert_eq!(
            parse_gemini(br#"{"bid":"1","last":"95230.00"}"#),
            Some(95230.0)
        );
        assert_eq!(parse_gemini(br#"{"result":"error"}"#), None);
    }

    #[test]
    fn exchange_order_is_stable() {
        for (i, ex) in Exchange::ALL.iter().enumerate() {
            assert_eq!(*ex as usize, i);
        }
    }
}
