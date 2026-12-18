# lnurlcash Price Aggregator

A small, fast Rust service that polls BTC tickers from **Coinbase, Kraken, Bitfinex, Bitstamp,
Binance, Coinmate and Gemini** on an interval and serves the aggregated rates as JSON.

It is a drop-in replacement for the Python `lnbits-price-aggregator`, with the same endpoints and
response shapes.

## Why it's fast

- **No work on the read path.** Each fetch cycle builds an immutable snapshot and swaps it in
  atomically (`arc-swap`). `/rates` and `/rate/{currency}` return JSON that was serialised once
  per cycle. Requests take no locks and do no copies or serialisation.
- **Concurrent fetching.** All exchanges, and every pair on per-pair exchanges, are requested in
  parallel over a shared keep-alive HTTP/2 connection pool. Coinbase is capped at 3 in-flight
  requests.
- **Tiny footprint.** It ships as a single static binary (about 5 MB) in a `scratch` image, with
  no shell and no interpreter. Typical RSS is about 30 MB.

## API

| Endpoint | Description |
|---|---|
| `GET /rates` | All configured currencies, with per-exchange prices and min/median/max |
| `GET /rate/{currency}` | One currency (case-insensitive) |
| `GET /rate/{currency}/{amount}` | Convert a fiat amount to sats, using the median and truncating |
| `GET /health` | `{"status":"ok"}` |
| `GET /` | Web UI. `curl`, `wget`, HTTPie and xh get the plain-text table instead |
| `GET /curl` | Plain-text table |
| `GET /openapi.json`, `/docs`, `/redoc` | OpenAPI 3.1 schema, Swagger UI and ReDoc |

```sh
curl -s localhost:8000/            # terminal table
curl -s localhost:8000/rates | jq
curl -s localhost:8000/rate/eur/100
```

Example `/rates` response:

```json
{
  "timestamp": "2026-05-07T12:34:56.789000Z",
  "base": "BTC",
  "rates": {
    "USD": {
      "median": 95230.25, "min": 95228.0, "max": 95232.0,
      "coinbase": 95230.5, "kraken": 95228.0, "bitfinex": 95231.2,
      "bitstamp": 95229.0, "binance": 95232.0, "coinmate": null, "gemini": 95230.0
    }
  }
}
```

A price of `null` means the exchange doesn't list the pair, or hasn't returned a price since
startup. A failed fetch keeps the last known value. The stats ignore `null` values. Errors use
the form `{"detail": "..."}` with these status codes:

- `503`: no data yet
- `404`: unknown currency
- `422`: bad amount

## Configuration

Settings come from environment variables. A `.env` file in the working directory is also read.

| Variable | Default | Description |
|---|---|---|
| `CURRENCIES` | `USD,EUR,CHF,GBP,CZK` | Comma-separated ISO 4217 codes, in output order |
| `FETCH_INTERVAL_SECONDS` | `60` | Refresh interval |
| `HOST` / `PORT` | `0.0.0.0` / `8000` | Listen address |
| `EXCHANGES_FILE` | `exchanges.json` | Exchange config. If the file is missing, a built-in copy is used |
| `RUST_LOG` | `info` | Log filter |

Use `exchanges.json` to enable or disable exchanges and to set URLs, timeouts, and supported
currencies or pairs:

| Key | Description |
|---|---|
| `timeout` | Default request timeout in seconds |
| `{exchange}.enabled` | `false` disables the exchange |
| `{exchange}.url` | API base URL |
| `{exchange}.timeout` | Per-exchange timeout, overriding the default |
| `{exchange}.currencies` | Supported codes (Bitfinex, Bitstamp, Gemini, and optionally Coinbase) |
| `{exchange}.pairs` | Map from currency to symbol (Binance, Coinmate) |
| `{exchange}.suffixes` | Map from currency to the result-key suffixes to try (Kraken) |

## Docker

```sh
make build && make run
# or
docker compose up --build
```

The image runs as `nobody` from `scratch`. `HEALTHCHECK` uses the binary's own
`price-aggregator healthcheck` subcommand, because the image has no curl or shell. To override
the exchange config without rebuilding, mount your own file at `/exchanges.json`.

## Development

You need a stable Rust toolchain, version 1.85 or newer.

```sh
cargo run              # dev server on :8000
make test              # cargo test
make lint              # rustfmt --check + clippy -D warnings
cargo build --release  # optimized binary (LTO, codegen-units=1, stripped)
```

## CI / CD

- **`ci.yml`** runs on every push and PR: rustfmt, clippy, and tests.
- **`release.yml`** runs on `vMAJOR.MINOR.PATCH` tags. It stamps the tag's version into
  `Cargo.toml`/`Cargo.lock`, builds a `linux/amd64` image, pushes it to Docker Hub as
  `lnurlcash/price-aggregator` (tags `X.Y.Z`, `X.Y`, `X`, `latest`), and creates a GitHub release
  with auto-generated notes. It needs the repo secrets `DOCKERHUB_USERNAME` and `DOCKERHUB_TOKEN`
  (a Docker Hub access token).

```sh
make release VERSION=1.0.1   # tags v1.0.1 and pushes the tag
```
