//! Immutable price snapshots and the lock-free cache that holds them.
//!
//! Each fetch cycle builds a new `Snapshot` (including pre-serialised JSON bodies)
//! and atomically swaps it in. Readers never block and never re-serialise.

use std::sync::Arc;

use arc_swap::ArcSwapOption;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap, SerializeStruct},
};

use crate::exchanges::{Exchange, N_EXCHANGES, Prices};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub median: Option<f64>,
}

/// min / max / median over the non-null prices (median of an even count is the mean
/// of the two middle values, matching Python's `statistics.median`).
pub fn stats(prices: &Prices) -> Stats {
    let mut buf = [0.0f64; N_EXCHANGES];
    let mut n = 0;
    for p in prices.iter().flatten() {
        buf[n] = *p;
        n += 1;
    }
    if n == 0 {
        return Stats::default();
    }
    let v = &mut buf[..n];
    v.sort_unstable_by(f64::total_cmp);
    let median = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    Stats {
        min: Some(v[0]),
        max: Some(v[n - 1]),
        median: Some(median),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CurrencyRates {
    pub code: String,
    pub prices: Prices,
    pub stats: Stats,
}

impl CurrencyRates {
    pub fn new(code: String, prices: Prices) -> Self {
        let stats = stats(&prices);
        Self {
            code,
            prices,
            stats,
        }
    }
}

/// Serialises as the per-currency `rates` object: median, min, max, then one key per exchange.
struct RatesObject<'a>(&'a CurrencyRates);

impl Serialize for RatesObject<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let r = self.0;
        let mut m = s.serialize_map(Some(3 + N_EXCHANGES))?;
        m.serialize_entry("median", &r.stats.median)?;
        m.serialize_entry("min", &r.stats.min)?;
        m.serialize_entry("max", &r.stats.max)?;
        for ex in Exchange::ALL {
            m.serialize_entry(ex.id(), &r.prices[ex as usize])?;
        }
        m.end()
    }
}

struct AllRates<'a>(&'a [CurrencyRates]);

impl Serialize for AllRates<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for r in self.0 {
            m.serialize_entry(&r.code, &RatesObject(r))?;
        }
        m.end()
    }
}

#[derive(Debug)]
pub struct Snapshot {
    pub updated: DateTime<Utc>,
    /// RFC 3339 with microseconds and `Z`, e.g. `2026-05-07T12:34:56.789000Z`.
    pub timestamp: String,
    /// In configured order.
    pub rates: Vec<CurrencyRates>,
    /// Pre-serialised `GET /rates` body.
    pub rates_body: Bytes,
    /// Pre-serialised `GET /rate/{currency}` bodies, parallel to `rates`.
    pub currency_bodies: Vec<Bytes>,
}

impl Snapshot {
    pub fn new(updated: DateTime<Utc>, rates: Vec<CurrencyRates>) -> Self {
        let timestamp = updated.to_rfc3339_opts(SecondsFormat::Micros, true);

        let rates_body = to_bytes(&RatesResponse {
            timestamp: &timestamp,
            rates: &rates,
        });
        let currency_bodies = rates
            .iter()
            .map(|r| {
                to_bytes(&CurrencyResponse {
                    timestamp: &timestamp,
                    rates: r,
                })
            })
            .collect();

        Self {
            updated,
            timestamp,
            rates,
            rates_body,
            currency_bodies,
        }
    }

    /// Case-insensitive lookup without allocating.
    pub fn find(&self, code: &str) -> Option<usize> {
        self.rates
            .iter()
            .position(|r| r.code.eq_ignore_ascii_case(code))
    }
}

fn to_bytes<T: Serialize>(v: &T) -> Bytes {
    // Serialising our own plain structs cannot fail.
    Bytes::from(serde_json::to_vec(v).expect("serialise snapshot"))
}

struct RatesResponse<'a> {
    timestamp: &'a str,
    rates: &'a [CurrencyRates],
}

impl Serialize for RatesResponse<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut st = s.serialize_struct("RatesResponse", 3)?;
        st.serialize_field("timestamp", self.timestamp)?;
        st.serialize_field("base", "BTC")?;
        st.serialize_field("rates", &AllRates(self.rates))?;
        st.end()
    }
}

struct CurrencyResponse<'a> {
    timestamp: &'a str,
    rates: &'a CurrencyRates,
}

impl Serialize for CurrencyResponse<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut st = s.serialize_struct("CurrencyRateResponse", 4)?;
        st.serialize_field("timestamp", self.timestamp)?;
        st.serialize_field("base", "BTC")?;
        st.serialize_field("currency", &self.rates.code)?;
        st.serialize_field("rates", &RatesObject(self.rates))?;
        st.end()
    }
}

/// Combines a fresh fetch with the previous snapshot: a fresh `None` (failed fetch)
/// keeps the last known price for that exchange/currency.
pub fn merge(
    currencies: &[String],
    fresh: Vec<Prices>,
    prev: Option<&Snapshot>,
) -> Vec<CurrencyRates> {
    currencies
        .iter()
        .zip(fresh)
        .enumerate()
        .map(|(i, (code, mut prices))| {
            if let Some(old) = prev
                .and_then(|p| p.rates.get(i))
                .filter(|o| &o.code == code)
            {
                for (new, old) in prices.iter_mut().zip(old.prices) {
                    if new.is_none() {
                        *new = old;
                    }
                }
            }
            CurrencyRates::new(code.clone(), prices)
        })
        .collect()
}

/// The shared cache. `None` until the first fetch cycle completes.
#[derive(Default)]
pub struct Cache(ArcSwapOption<Snapshot>);

impl Cache {
    pub fn load(&self) -> Option<Arc<Snapshot>> {
        self.0.load_full()
    }

    pub fn store(&self, snap: Snapshot) {
        self.0.store(Some(Arc::new(snap)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: [Option<f64>; 7]) -> Prices {
        v
    }

    #[test]
    fn stats_odd_even_empty() {
        let odd = p([Some(3.0), Some(1.0), Some(2.0), None, None, None, None]);
        assert_eq!(
            stats(&odd),
            Stats {
                min: Some(1.0),
                max: Some(3.0),
                median: Some(2.0)
            }
        );

        let even = p([None, Some(42000.0), Some(42001.0), None, None, None, None]);
        assert_eq!(stats(&even).median, Some(42000.5));

        assert_eq!(stats(&[None; 7]), Stats::default());
    }

    #[test]
    fn merge_keeps_last_known_value() {
        let cur = vec!["USD".to_string()];
        let first = merge(
            &cur,
            vec![p([Some(1.0), Some(2.0), None, None, None, None, None])],
            None,
        );
        let snap = Snapshot::new(Utc::now(), first);
        let second = merge(
            &cur,
            vec![p([None, Some(5.0), None, None, None, None, None])],
            Some(&snap),
        );
        assert_eq!(second[0].prices[0], Some(1.0)); // retained
        assert_eq!(second[0].prices[1], Some(5.0)); // updated
        assert_eq!(second[0].prices[2], None); // never seen
        assert_eq!(second[0].stats.median, Some(3.0));
    }

    #[test]
    fn snapshot_json_shape_and_order() {
        let rates = vec![CurrencyRates::new(
            "USD".into(),
            p([Some(45000.0), None, None, None, None, None, None]),
        )];
        let ts = DateTime::parse_from_rfc3339("2026-05-07T12:34:56.789Z")
            .unwrap()
            .to_utc();
        let snap = Snapshot::new(ts, rates);
        assert_eq!(
            std::str::from_utf8(&snap.rates_body).unwrap(),
            r#"{"timestamp":"2026-05-07T12:34:56.789000Z","base":"BTC","rates":{"USD":{"median":45000.0,"min":45000.0,"max":45000.0,"coinbase":45000.0,"kraken":null,"bitfinex":null,"bitstamp":null,"binance":null,"coinmate":null,"gemini":null}}}"#
        );
        let one: serde_json::Value = serde_json::from_slice(&snap.currency_bodies[0]).unwrap();
        assert_eq!(one["currency"], "USD");
        assert_eq!(one["rates"]["coinbase"], 45000.0);
        assert_eq!(snap.find("usd"), Some(0));
        assert_eq!(snap.find("JPY"), None);
    }
}
