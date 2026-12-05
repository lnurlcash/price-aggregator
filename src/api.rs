//! HTTP routes. Every rate endpoint reads the current snapshot via a single atomic
//! load; `/rates` and `/rate/{currency}` return pre-serialised bytes.

use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use bytes::Bytes;
use chrono::Utc;
use serde::Serialize;
use serde_json::json;
use tower_http::{compression::CompressionLayer, cors::CorsLayer};

use crate::{exchanges::Exchange, overview, state::Cache};

pub struct AppState {
    pub cache: Cache,
    pub currencies: Vec<String>,
    pub interval_secs: u64,
    index_html: Bytes,
    openapi_json: Bytes,
}

impl AppState {
    pub fn new(currencies: Vec<String>, interval_secs: u64) -> Self {
        let index_html = Bytes::from(
            include_str!("../static/index.html")
                .replace("{{INTERVAL}}", &interval_secs.to_string()),
        );
        let openapi_json = Bytes::from(openapi(&currencies, interval_secs).to_string());
        Self {
            cache: Cache::default(),
            currencies,
            interval_secs,
            index_html,
            openapi_json,
        }
    }
}

type Shared = Arc<AppState>;

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/curl", get(curl_overview))
        .route("/rates", get(rates))
        .route("/rate/{currency}", get(rate))
        .route("/rate/{currency}/{amount}", get(convert))
        .route("/health", get(health))
        .route("/openapi.json", get(openapi_json))
        .route("/docs", get(|| async { html(DOCS_HTML) }))
        .route("/redoc", get(|| async { html(REDOC_HTML) }))
        .route("/favicon.svg", get(favicon))
        .route("/favicon.ico", get(favicon))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "Not Found") })
        .layer(CompressionLayer::new().gzip(true))
        .layer(CorsLayer::very_permissive().allow_credentials(false))
        .with_state(state)
}

// ── Helpers ────────────────────────────────────────────────────────────────

const JSON: HeaderValue = HeaderValue::from_static("application/json");
const NO_DATA: &str = "No rate data available yet";

fn json_bytes(body: Bytes) -> Response {
    ([(header::CONTENT_TYPE, JSON)], body).into_response()
}

fn html(body: impl Into<Bytes>) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        body.into(),
    )
        .into_response()
}

fn error(status: StatusCode, detail: impl Into<String>) -> Response {
    let body = serde_json::to_vec(&json!({ "detail": detail.into() })).unwrap_or_default();
    (status, [(header::CONTENT_TYPE, JSON)], body).into_response()
}

// ── Handlers ───────────────────────────────────────────────────────────────

async fn rates(State(s): State<Shared>) -> Response {
    match s.cache.load() {
        Some(snap) => json_bytes(snap.rates_body.clone()),
        None => error(StatusCode::SERVICE_UNAVAILABLE, NO_DATA),
    }
}

async fn rate(State(s): State<Shared>, Path(currency): Path<String>) -> Response {
    let Some(snap) = s.cache.load() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, NO_DATA);
    };
    match snap.find(&currency) {
        Some(i) => json_bytes(snap.currency_bodies[i].clone()),
        None => not_configured(&currency),
    }
}

fn not_configured(currency: &str) -> Response {
    error(
        StatusCode::NOT_FOUND,
        format!("Currency {} not configured", currency.to_ascii_uppercase()),
    )
}

#[derive(Serialize)]
struct ConvertResponse<'a> {
    timestamp: &'a str,
    currency: &'a str,
    amount: f64,
    sats: i64,
    rate: f64,
}

async fn convert(
    State(s): State<Shared>,
    Path((currency, amount)): Path<(String, String)>,
) -> Response {
    let amount = match amount.trim().parse::<f64>() {
        Ok(a) if a.is_finite() => a,
        _ => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("Invalid amount {amount:?}: expected a finite number"),
            );
        }
    };
    let Some(snap) = s.cache.load() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, NO_DATA);
    };
    let Some(i) = snap.find(&currency) else {
        return not_configured(&currency);
    };
    let r = &snap.rates[i];
    let Some(median) = r.stats.median else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("No median price available for {}", r.code),
        );
    };
    // Truncate toward zero, like Python's int(); `as` saturates on overflow.
    let sats = (amount / median * 100_000_000.0) as i64;
    let body = ConvertResponse {
        timestamp: &snap.timestamp,
        currency: &r.code,
        amount,
        sats,
        rate: median,
    };
    json_bytes(Bytes::from(serde_json::to_vec(&body).unwrap_or_default()))
}

async fn health() -> Response {
    json_bytes(Bytes::from_static(br#"{"status":"ok"}"#))
}

async fn openapi_json(State(s): State<Shared>) -> Response {
    json_bytes(s.openapi_json.clone())
}

/// Browsers get the web page; curl/wget/HTTPie get the text table.
async fn index(State(s): State<Shared>, headers: HeaderMap) -> Response {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let is_cli = ["curl/", "Wget/", "HTTPie/", "xh/"]
        .iter()
        .any(|p| ua.starts_with(p));
    if is_cli {
        curl_overview(State(s)).await
    } else {
        html(s.index_html.clone())
    }
}

async fn curl_overview(State(s): State<Shared>) -> Response {
    let text = match s.cache.load() {
        Some(snap) => overview::render(&snap, s.interval_secs, Utc::now()),
        None => "lnurlcash Price Aggregator — fetching prices, please wait...\n".to_string(),
    };
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        text,
    )
        .into_response()
}

async fn favicon() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("image/svg+xml"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400"),
            ),
        ],
        FAVICON_SVG,
    )
        .into_response()
}

const FAVICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#0b0f0d"/><path d="M36 6 14 36h15l-3 22 24-32H35z" fill="#2ee6a6"/></svg>"##;

const DOCS_HTML: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Price Aggregator API</title><link rel="icon" href="/favicon.svg">
<link rel="stylesheet" href="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5.17.14/swagger-ui.css">
</head><body><div id="swagger-ui"></div>
<script src="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5.17.14/swagger-ui-bundle.js"></script>
<script>SwaggerUIBundle({url: '/openapi.json', dom_id: '#swagger-ui'});</script>
</body></html>"#;

const REDOC_HTML: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Price Aggregator API</title><link rel="icon" href="/favicon.svg">
</head><body><redoc spec-url="/openapi.json"></redoc>
<script src="https://cdn.jsdelivr.net/npm/redoc@2.1.5/bundles/redoc.standalone.js"></script>
</body></html>"#;

// ── OpenAPI ────────────────────────────────────────────────────────────────

fn openapi(currencies: &[String], interval_secs: u64) -> serde_json::Value {
    let null_desc = "`null` if the pair is unlisted or no price has been received since startup.";
    let mut rate_props = serde_json::Map::new();
    for (k, d) in [
        (
            "median",
            "Median price across all exchanges that returned data. With two sources this equals their mean.",
        ),
        (
            "min",
            "Lowest price across all exchanges that returned data.",
        ),
        (
            "max",
            "Highest price across all exchanges that returned data.",
        ),
    ] {
        rate_props.insert(
            k.into(),
            json!({"type": ["number", "null"], "readOnly": true,
                   "description": format!("{d} `null` if no exchange returned data.")}),
        );
    }
    for ex in Exchange::ALL {
        let extra = match ex {
            Exchange::Binance => " USD uses BTCUSDT.",
            Exchange::Coinmate => " Czech exchange.",
            _ => "",
        };
        rate_props.insert(
            ex.id().into(),
            json!({"type": ["number", "null"],
                   "description": format!("Last traded price on {}.{extra} {null_desc}", ex.label())}),
        );
    }
    let all_keys: Vec<&str> = ["median", "min", "max"]
        .into_iter()
        .chain(Exchange::ALL.map(Exchange::id))
        .collect();
    let ts = json!({"type": "string", "format": "date-time",
                    "description": "UTC timestamp of the last completed background fetch."});
    let err = |d: &str| json!({"description": d, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Error"}}}});
    let ok = |schema: &str, d: &str| json!({"description": d, "content": {"application/json": {"schema": {"$ref": format!("#/components/schemas/{schema}")}}}});
    let currency_param = json!({"name": "currency", "in": "path", "required": true,
        "description": "ISO 4217 code (case-insensitive).",
        "schema": {"type": "string", "examples": currencies}});

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "lnurlcash Price Aggregator",
            "version": env!("CARGO_PKG_VERSION"),
            "license": {"name": "MIT", "identifier": "MIT"},
            "description": format!(
    "Real-time BTC price aggregator that polls **Coinbase**, **Kraken**, **Bitfinex**, **Bitstamp**, \
    **Binance**, **Coinmate**, and **Gemini** every {interval_secs} s and serves the results from an in-memory cache.\n\n\
    Per-currency statistics (min, max, median) are computed across all exchanges with a known price.\n\n\
    ## Notes\n\n\
    - A `null` exchange value means the exchange does not list that pair, or has never returned a price since startup. \
    Failed fetches preserve the last known value.\n\
    - Statistics exclude `null` sources — with two live sources the median equals their mean.\n\
    - `timestamp` is when the last background fetch completed.\n\
    - Configured currencies: {}.", currencies.join(", "))
        },
        "tags": [
            {"name": "rates", "description": "BTC price data aggregated from multiple exchanges."},
            {"name": "ops", "description": "Operational endpoints for health checks and monitoring."}
        ],
        "paths": {
            "/rates": {"get": {
                "tags": ["rates"], "summary": "Get current BTC prices", "operationId": "get_rates",
                "description": "Most recent cached BTC prices for every configured currency, per exchange plus statistics. Never blocks on a live exchange request.",
                "responses": {
                    "200": ok("RatesResponse", "BTC price snapshot across all configured currencies."),
                    "503": err("No price data yet; the first fetch after startup is still running.")
                }
            }},
            "/rate/{currency}": {"get": {
                "tags": ["rates"], "summary": "Get BTC price for one currency", "operationId": "get_rate",
                "parameters": [currency_param],
                "responses": {
                    "200": ok("CurrencyRateResponse", "Exchange breakdown and statistics for the currency."),
                    "404": err("Currency not configured on this server."),
                    "503": err("No price data available yet.")
                }
            }},
            "/rate/{currency}/{amount}": {"get": {
                "tags": ["rates"], "summary": "Convert fiat amount to satoshis", "operationId": "convert_to_sats",
                "description": "Converts `amount` units of `currency` to satoshis using the current median BTC price, truncated to a whole satoshi.",
                "parameters": [currency_param, {"name": "amount", "in": "path", "required": true,
                    "description": "Fiat amount.", "schema": {"type": "number"}}],
                "responses": {
                    "200": ok("ConvertResponse", "Satoshi equivalent of the given fiat amount."),
                    "404": err("Currency not configured on this server."),
                    "422": err("Amount is not a finite number."),
                    "503": err("No price data yet, or no median for this currency.")
                }
            }},
            "/health": {"get": {
                "tags": ["ops"], "summary": "Health check", "operationId": "health",
                "responses": {"200": {"description": "Server is healthy.", "content": {"application/json": {"schema": {
                    "type": "object", "properties": {"status": {"const": "ok"}}, "required": ["status"]}}}}}
            }}
        },
        "components": {"schemas": {
            "ExchangeRates": {"type": "object", "description": "BTC price data for one fiat currency, by exchange.",
                "properties": rate_props, "required": all_keys},
            "RatesResponse": {"type": "object", "required": ["timestamp", "base", "rates"], "properties": {
                "timestamp": ts, "base": {"const": "BTC"},
                "rates": {"type": "object", "additionalProperties": {"$ref": "#/components/schemas/ExchangeRates"},
                          "description": "Keyed by ISO 4217 currency code."}}},
            "CurrencyRateResponse": {"type": "object", "required": ["timestamp", "base", "currency", "rates"], "properties": {
                "timestamp": ts, "base": {"const": "BTC"}, "currency": {"type": "string"},
                "rates": {"$ref": "#/components/schemas/ExchangeRates"}}},
            "ConvertResponse": {"type": "object", "required": ["timestamp", "currency", "amount", "sats", "rate"], "properties": {
                "timestamp": ts, "currency": {"type": "string"}, "amount": {"type": "number"},
                "sats": {"type": "integer", "description": "Equivalent value in satoshis (truncated)."},
                "rate": {"type": "number", "description": "Median BTC price used for the conversion."}}},
            "Error": {"type": "object", "required": ["detail"], "properties": {"detail": {"type": "string"}}}
        }}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{CurrencyRates, Snapshot};
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::Value;
    use tower::ServiceExt;

    fn ex(v: [Option<f64>; 7]) -> [Option<f64>; 7] {
        v
    }

    fn full_data() -> Vec<CurrencyRates> {
        [
            (
                "USD",
                ex([
                    Some(45000.0),
                    Some(44999.0),
                    Some(45001.0),
                    Some(44998.0),
                    Some(45002.0),
                    Some(45003.0),
                    Some(45004.0),
                ]),
            ),
            (
                "EUR",
                ex([
                    Some(38000.0),
                    Some(37999.0),
                    Some(38001.0),
                    Some(37997.0),
                    Some(38003.0),
                    Some(38004.0),
                    Some(38005.0),
                ]),
            ),
            (
                "CHF",
                ex([None, Some(42000.0), Some(42001.0), None, None, None, None]),
            ),
            (
                "GBP",
                ex([
                    Some(35000.0),
                    Some(34999.0),
                    Some(35001.0),
                    Some(34996.0),
                    None,
                    None,
                    Some(35003.0),
                ]),
            ),
            (
                "CZK",
                ex([None, None, None, None, None, Some(2850000.0), None]),
            ),
        ]
        .into_iter()
        .map(|(c, p)| CurrencyRates::new(c.into(), p))
        .collect()
    }

    fn app(data: Option<Vec<CurrencyRates>>) -> Router {
        let currencies = ["USD", "EUR", "CHF", "GBP", "CZK"]
            .map(String::from)
            .to_vec();
        let state = Arc::new(AppState::new(currencies, 60));
        if let Some(d) = data {
            state.cache.store(Snapshot::new(Utc::now(), d));
        }
        router(state)
    }

    async fn call(app: Router, uri: &str) -> (StatusCode, Value) {
        let (status, body) = call_raw(app, uri, None).await;
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn call_raw(app: Router, uri: &str, ua: Option<&str>) -> (StatusCode, Bytes) {
        let mut req = Request::get(uri);
        if let Some(ua) = ua {
            req = req.header(header::USER_AGENT, ua);
        }
        let resp = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        (
            status,
            to_bytes(resp.into_body(), usize::MAX).await.unwrap(),
        )
    }

    #[tokio::test]
    async fn health_ok() {
        let (s, b) = call(app(None), "/health").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b, json!({"status": "ok"}));
    }

    #[tokio::test]
    async fn empty_cache_returns_503() {
        for uri in ["/rates", "/rate/USD", "/rate/USD/500"] {
            let (s, b) = call(app(None), uri).await;
            assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert_eq!(b["detail"], NO_DATA);
        }
    }

    #[tokio::test]
    async fn rates_schema_and_stats() {
        let (s, b) = call(app(Some(full_data())), "/rates").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["base"], "BTC");
        assert!(b["timestamp"].as_str().unwrap().contains('T'));
        let keys: Vec<&String> = b["rates"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["USD", "EUR", "CHF", "GBP", "CZK"]);
        let usd = &b["rates"]["USD"];
        assert_eq!(usd["min"], 44998.0);
        assert_eq!(usd["max"], 45004.0);
        assert_eq!(usd["median"], 45001.0);
        let chf = &b["rates"]["CHF"];
        assert_eq!(chf["coinbase"], Value::Null);
        assert_eq!(chf["median"], 42000.5);
    }

    #[tokio::test]
    async fn rates_all_null_stats() {
        let (_, b) = call(
            app(Some(vec![CurrencyRates::new("USD".into(), [None; 7])])),
            "/rates",
        )
        .await;
        assert_eq!(b["rates"]["USD"]["median"], Value::Null);
        assert_eq!(b["rates"]["USD"]["min"], Value::Null);
    }

    #[tokio::test]
    async fn single_currency_case_insensitive() {
        let (s, b) = call(app(Some(full_data())), "/rate/usd").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["currency"], "USD");
        assert_eq!(b["base"], "BTC");
        assert_eq!(b["rates"]["coinbase"], 45000.0);
    }

    #[tokio::test]
    async fn unknown_currency_404() {
        for uri in ["/rate/JPY", "/rate/jpy/1000"] {
            let (s, b) = call(app(Some(full_data())), uri).await;
            assert_eq!(s, StatusCode::NOT_FOUND);
            assert_eq!(b["detail"], "Currency JPY not configured");
        }
    }

    #[tokio::test]
    async fn convert_ok() {
        let (s, b) = call(app(Some(full_data())), "/rate/USD/1000").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["currency"], "USD");
        assert_eq!(b["amount"], 1000.0);
        assert_eq!(b["rate"], 45001.0);
        assert_eq!(b["sats"], (1000.0 / 45001.0 * 100_000_000.0) as i64);
        assert_eq!(b["sats"], 2222172);
    }

    #[tokio::test]
    async fn convert_errors() {
        let (s, _) = call(
            app(Some(vec![CurrencyRates::new("USD".into(), [None; 7])])),
            "/rate/USD/1000",
        )
        .await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        for bad in ["abc", "inf", "NaN"] {
            let (s, _) = call(app(Some(full_data())), &format!("/rate/USD/{bad}")).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
        }
    }

    #[tokio::test]
    async fn unknown_route_404_json() {
        let (s, b) = call(app(None), "/nope").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(b["detail"], "Not Found");
    }

    #[tokio::test]
    async fn index_serves_html_to_browsers_and_text_to_curl() {
        let (_, html) = call_raw(app(Some(full_data())), "/", Some("Mozilla/5.0")).await;
        let html = std::str::from_utf8(&html).unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(!html.contains("{{INTERVAL}}"));
        let (_, txt) = call_raw(app(Some(full_data())), "/", Some("curl/8.5.0")).await;
        assert!(std::str::from_utf8(&txt).unwrap().contains("BTC/CZK"));
    }

    #[tokio::test]
    async fn openapi_is_valid_json() {
        let (s, b) = call(app(None), "/openapi.json").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["openapi"], "3.1.0");
        assert!(b["paths"]["/rate/{currency}/{amount}"].is_object());
    }
}
