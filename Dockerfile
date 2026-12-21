# Basewright container image: one static program on a small base.
#   docker build -t basewright .
#   docker run -d -p 127.0.0.1:8080:8080 -v keelson-data:/data basewright
FROM rust:1-alpine AS build
RUN apk add --no-cache build-base
WORKDIR /src
COPY . .
RUN cargo build --locked --release -p basewright && strip target/release/basewright

FROM alpine:3
RUN adduser -D -u 10001 basewright && mkdir /data && chown basewright /data
COPY --from=build /src/target/release/basewright /usr/local/bin/basewright
COPY scripts/container.sh /usr/local/bin/basewright-healthcheck
USER basewright
# Everything that must survive a restart lives in /data: mount a volume there.
VOLUME /data
# The port is 8080 unless the platform sets PORT (or you set BASEWRIGHT_PORT).
# The binary applies container defaults after checking the environment.
ENV BASEWRIGHT_CONTAINER=1
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s CMD ["basewright-healthcheck"]
ENTRYPOINT ["basewright"]
CMD ["serve"]
