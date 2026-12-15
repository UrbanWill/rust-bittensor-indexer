FROM rust:1.99.1-bookworm@sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c AS chef
RUN cargo install cargo-chef --locked --version 0.1.78
WORKDIR /build

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
ENV SQLX_OFFLINE=true
COPY --from=planner /build/recipe.json recipe.json
RUN cargo chef cook --release --locked --bin bt-indexer --recipe-path recipe.json
COPY . .
ARG BT_GIT_COMMIT=unknown
RUN cargo build --release --locked --bin bt-indexer

# Debian 12, as the builder, so the binary finds the glibc it was linked against.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
LABEL org.opencontainers.image.source="https://github.com/UrbanWill/rust-bittensor-indexer"
LABEL org.opencontainers.image.licenses="MIT OR Apache-2.0"
COPY --from=builder /build/target/release/bt-indexer /usr/local/bin/bt-indexer
USER nonroot
ENTRYPOINT ["/usr/local/bin/bt-indexer"]
