# Derleme aşaması
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

# Çalışma aşaması
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd --system --gid 10001 gozcu \
    && useradd --system --uid 10001 --gid gozcu --home-dir /home/gozcu --create-home --shell /usr/sbin/nologin gozcu \
    && mkdir -p /data /config \
    && chown gozcu:gozcu /data /config

COPY --from=build /src/target/release/gozcu /usr/local/bin/gozcu

WORKDIR /data
VOLUME ["/data", "/config"]
USER gozcu
ENV RUST_LOG=gozcu=info

ENTRYPOINT ["gozcu", "-c", "/config/gozcu.toml"]
CMD ["calistir"]
