FROM rust:1-bookworm AS build
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends clang pkg-config cmake && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release --bin autoposter

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/* \
    && install -d -m 700 -o 65532 -g 65532 /session
COPY --from=build /build/target/release/autoposter /usr/local/bin/autoposter
ENV SESSION_PATH=/session/user.sqlite
USER 65532:65532
HEALTHCHECK --interval=45s --timeout=10s CMD curl --fail --silent "http://127.0.0.1:${PORT:-3000}/health" || exit 1
ENTRYPOINT ["autoposter"]
