# The gnomon server's container image (#69): the static musl binary that
# scripts/build-linux.sh builds, on a base image with CA certificates (the
# Store verifies the database's certificate against the platform's roots)
# and a non-root user, and nothing else: no shell, no libc, no package manager.
#
# The build context holds gnomon-amd64, gnomon-arm64 and the repository's
# LICENSE and THIRD-PARTY-NOTICES, and buildx picks the binary for each
# platform:
#
#   docker buildx build --platform linux/amd64,linux/arm64 \
#     -f crates/gnomon-server/Dockerfile <context>
#
# Run it with GNOMON_DATABASE_URL and a configuration file:
#
#   docker run -e GNOMON_DATABASE_URL=... -v ./gnomon.toml:/etc/gnomon/gnomon.toml:ro \
#     -p 8080:8080 ghcr.io/matthew-a-gordon/gnomon serve --config /etc/gnomon/gnomon.toml
#
# The image has no HEALTHCHECK, since it holds no HTTP client: point the
# orchestrator's HTTP probes at GET /healthz (liveness) and GET /readyz
# (readiness) on port 8080.

# distroless static, Debian 12, nonroot tag (uid 65532), by digest.
FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab

ARG TARGETARCH
COPY --chmod=0555 gnomon-${TARGETARCH} /usr/local/bin/gnomon
COPY --chmod=0444 LICENSE THIRD-PARTY-NOTICES /usr/share/doc/gnomon/

# server.listen defaults to 127.0.0.1:8080, which no one outside the
# container could reach. The variable is laid over the configuration file.
ENV GNOMON_SERVER__LISTEN=0.0.0.0:8080
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/gnomon"]
CMD ["serve"]
