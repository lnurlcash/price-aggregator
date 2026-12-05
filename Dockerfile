# syntax=docker/dockerfile:1

# ── Build: fully static musl binary ─────────────────────────────────────────
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev gcc make ca-certificates
WORKDIR /src

# Cache dependency builds separately from source changes.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src static \
 && echo 'fn main() {}' > src/main.rs \
 && touch static/index.html \
 && cargo build --release --locked \
 && rm -rf src static

COPY exchanges.json ./
COPY static ./static
COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

# ── Runtime: empty image + binary + CA bundle ───────────────────────────────
FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /src/target/release/price-aggregator /price-aggregator
COPY exchanges.json /exchanges.json

ENV EXCHANGES_FILE=/exchanges.json \
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
USER 65534:65534
EXPOSE 8000

HEALTHCHECK --interval=15s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/price-aggregator", "healthcheck"]

ENTRYPOINT ["/price-aggregator"]
