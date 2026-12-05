//! Plain-text overview table for terminals (`curl http://host/curl`).

use std::fmt::Write;

use chrono::{DateTime, Utc};

use crate::{exchanges::Exchange, state::Snapshot};

const COL: usize = 13;
const PAIR_W: usize = 9;

/// `95230.5` → `"95,230.50"`
pub fn fmt_price(p: f64) -> String {
    let s = format!("{:.2}", p.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let mut out = String::with_capacity(s.len() + int.len() / 3 + 1);
    if p.is_sign_negative() && p != 0.0 {
        out.push('-');
    }
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.push('.');
    out.push_str(frac);
    out
}

fn cell(out: &mut String, p: Option<f64>) {
    match p {
        Some(p) => write!(out, "  {:>COL$}", fmt_price(p)),
        None => write!(out, "  {:>COL$}", "—"),
    }
    .ok();
}

pub fn ago(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let s = (now - ts).num_seconds().max(0);
    match s {
        0..60 => format!("{s}s ago"),
        60..3600 => format!("{}m {}s ago", s / 60, s % 60),
        _ => format!("{}h {}m ago", s / 3600, (s % 3600) / 60),
    }
}

pub fn render(snap: &Snapshot, interval_secs: u64, now: DateTime<Utc>) -> String {
    let mut header = format!("  {:<PAIR_W$}", "Pair");
    for h in ["Median", "Min", "Max"]
        .into_iter()
        .chain(Exchange::ALL.map(Exchange::label))
    {
        write!(header, "  {h:>COL$}").ok();
    }
    let rule = format!("  {}", "─".repeat(header.chars().count() - 2));
    let ts = snap.updated.format("%Y-%m-%d %H:%M:%S UTC");

    let mut out = String::with_capacity(256 + snap.rates.len() * header.len());
    out.push('\n');
    writeln!(out, "{:<40}  {ts}", "  ₿  lnurlcash Price Aggregator").ok();
    out.push('\n');
    writeln!(out, "{header}\n{rule}").ok();
    for r in &snap.rates {
        write!(out, "  {:<PAIR_W$}", format!("BTC/{}", r.code)).ok();
        cell(&mut out, r.stats.median);
        cell(&mut out, r.stats.min);
        cell(&mut out, r.stats.max);
        for p in r.prices {
            cell(&mut out, p);
        }
        out.push('\n');
    }
    writeln!(out, "{rule}\n").ok();
    writeln!(
        out,
        "  updated {}  ·  refreshes every {interval_secs}s  ·  / web  ·  /rates JSON  ·  /docs API\n",
        ago(snap.updated, now)
    )
    .ok();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::CurrencyRates;
    use chrono::Duration;

    #[test]
    fn price_formatting() {
        assert_eq!(fmt_price(95230.5), "95,230.50");
        assert_eq!(fmt_price(2849500.0), "2,849,500.00");
        assert_eq!(fmt_price(999.999), "1,000.00");
        assert_eq!(fmt_price(12.0), "12.00");
        assert_eq!(fmt_price(-1234.5), "-1,234.50");
    }

    #[test]
    fn ago_formatting() {
        let now = Utc::now();
        assert_eq!(ago(now - Duration::seconds(5), now), "5s ago");
        assert_eq!(ago(now - Duration::seconds(125), now), "2m 5s ago");
        assert_eq!(ago(now - Duration::seconds(7300), now), "2h 1m ago");
    }

    #[test]
    fn renders_rows_with_aligned_columns() {
        let snap = Snapshot::new(
            Utc::now(),
            vec![
                CurrencyRates::new(
                    "USD".into(),
                    [Some(95230.5), None, None, None, None, None, None],
                ),
                CurrencyRates::new("CZK".into(), [None; 7]),
            ],
        );
        let text = render(&snap, 60, snap.updated);
        let lines: Vec<&str> = text.lines().collect();
        let usd = lines.iter().find(|l| l.contains("BTC/USD")).unwrap();
        let czk = lines.iter().find(|l| l.contains("BTC/CZK")).unwrap();
        assert!(usd.contains("95,230.50"));
        assert_eq!(usd.chars().count(), czk.chars().count());
        assert!(text.contains("refreshes every 60s"));
    }
}
