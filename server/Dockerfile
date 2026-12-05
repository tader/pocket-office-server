FROM rust:1.99-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY web ./web
ARG POCKET_BUILD_COMMIT=unknown
ENV POCKET_BUILD_COMMIT=${POCKET_BUILD_COMMIT}
RUN --mount=type=cache,id=pocket-gemini-registry,target=/usr/local/cargo/registry --mount=type=cache,id=pocket-gemini-target,target=/app/target cargo build --release --locked && cp /app/target/release/pocket-server /tmp/pocket-server
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* && useradd -u 10001 pocket && mkdir /data && chown pocket /data
COPY --from=build /tmp/pocket-server /usr/local/bin/
USER pocket
ENV POCKET_DB=/data/pocket.sqlite POCKET_LISTEN=0.0.0.0:8788
VOLUME /data
EXPOSE 8788
CMD ["pocket-server"]
