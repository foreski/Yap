# Build: docker build -f deploy/Dockerfile -t yap-server .
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p yap-server

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --home /data yap && mkdir -p /data && chown yap /data
COPY --from=build /src/target/release/yap-server /usr/local/bin/yap-server
USER yap
VOLUME /data
ENV YAP_DB=sqlite:///data/yap.db YAP_BIND=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["yap-server", "serve", "--trust-proxy"]
