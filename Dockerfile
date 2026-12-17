# syntax=docker/dockerfile:1

FROM rust:1-trixie AS builder

WORKDIR /build

ARG FIRECLICK_VERSION=0.1.0
ARG FIRECLICK_COMMIT=unknown

COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY references/ references/

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/build/target \
    FIRECLICK_VERSION="${FIRECLICK_VERSION}" \
    FIRECLICK_COMMIT="${FIRECLICK_COMMIT}" \
    cargo build --release --locked -p fireclick-cli \
 && install -m 0755 /build/target/release/fireclick /usr/local/bin/fireclick


FROM debian:trixie-slim AS runtime

ARG APP_UID=2000
ARG APP_GID=2000
ARG FIRECLICK_VERSION=0.1.0
ARG FIRECLICK_COMMIT=unknown

ENV DEBIAN_FRONTEND=noninteractive \
    FIRECLICK_VERSION=${FIRECLICK_VERSION} \
    FIRECLICK_COMMIT=${FIRECLICK_COMMIT}

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates \
      curl \
      git \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g "${APP_GID}" app \
    && useradd -u "${APP_UID}" -g "${APP_GID}" -M -d /tmp -s /usr/sbin/nologin app

COPY --from=builder /usr/local/bin/fireclick /usr/local/bin/fireclick

USER ${APP_UID}:${APP_GID}

ENTRYPOINT ["/usr/local/bin/fireclick"]
