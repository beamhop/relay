FROM oven/bun:1 AS ui
WORKDIR /ui
COPY ui/package.json ui/bun.lock ./
RUN bun install --frozen-lockfile
COPY ui ./
RUN bun run build

FROM rust:1-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev make && rustup target add wasm32-unknown-unknown
WORKDIR /src
COPY . .
COPY --from=ui /ui/dist ui/dist
RUN cargo build --release --locked \
 && cd plugins && cargo build --release --locked --target wasm32-unknown-unknown -p spam-filter

FROM debian:bookworm-slim
RUN useradd --uid 1000 --create-home beamhop && mkdir -p /data /plugins && chown beamhop /data
COPY --from=build /src/target/release/beamhop /usr/local/bin/beamhop
COPY --from=build /src/plugins/target/wasm32-unknown-unknown/release/spam_filter.wasm /plugins/spam-filter.wasm
ENV BEAMHOP_DATA_DIR=/data BEAMHOP_PLUGINS_DIR=/plugins
USER beamhop
VOLUME /data
EXPOSE 3334
STOPSIGNAL SIGTERM
ENTRYPOINT ["beamhop"]
