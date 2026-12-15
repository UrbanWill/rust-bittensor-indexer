# The tag is the toolchain of rust-toolchain.toml. Cargo refuses to build with an older one,
# because Cargo.toml names the same version as `rust-version`.
FROM rust:1.99.1-bookworm@sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c AS chef
RUN cargo install cargo-chef --locked --version 0.1.78
WORKDIR /build

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
ENV SQLX_OFFLINE=true
COPY --from=planner /build/recipe.json recipe.json
# The recipe changes only when a manifest or Cargo.lock does, so a change to our code reuses this
# layer and compiles only the workspace crates.
RUN cargo chef cook --release --locked --bin bt-indexer --recipe-path recipe.json
COPY . .
# The context has no .git, so the build script takes the commit from here.
ARG BT_GIT_COMMIT=unknown
RUN cargo build --release --locked --bin bt-indexer

# Debian 12, as the builder, so the binary finds the glibc it was linked against. The image has
# CA certificates for a wss:// node, and no shell and no package manager.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
LABEL org.opencontainers.image.source="https://github.com/UrbanWill/rust-bittensor-indexer"
LABEL org.opencontainers.image.licenses="MIT OR Apache-2.0"
COPY --from=builder /build/target/release/bt-indexer /usr/local/bin/bt-indexer
USER nonroot
ENTRYPOINT ["/usr/local/bin/bt-indexer"]
