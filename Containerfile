# SPDX-License-Identifier: AGPL-3.0-or-later
FROM docker.io/library/rust:1.100.1-trixie@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f AS build
WORKDIR /src
RUN cargo install cargo-auditable --version 0.7.8 --locked
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo auditable build --locked --release --bin clanker && mkdir -p /out/data && chmod 0700 /out/data

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
LABEL org.opencontainers.image.source="https://github.com/Linus-Sexy-Tips/clanker" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later"
WORKDIR /app
COPY LICENSE ./
COPY --from=build /src/target/release/clanker /app/clanker
COPY --from=build --chown=65532:65532 /out/data /data
USER 65532:65532
HEALTHCHECK --interval=60s --timeout=10s --start-period=120s --retries=3 \
    CMD ["/app/clanker", "--healthcheck"]
ENTRYPOINT ["/app/clanker"]
