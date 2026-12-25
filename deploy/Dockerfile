# The server image, around a program built beforehand (tools/build-server.sh). Published as
# ghcr.io/flanderdev-nsfw/sharezone-server by the release pipeline.
# Everything that has to run happens in the first stage, on the machine that builds: so either
# machine can build the image for both processors, without emulation.
FROM --platform=$BUILDPLATFORM debian:trixie-slim AS files
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
 && useradd --system --uid 10001 --no-create-home sharezone

FROM debian:trixie-slim
ARG TARGETARCH
COPY --from=files /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=files /etc/passwd /etc/group /etc/
COPY --chmod=755 bin/$TARGETARCH/sharezone-server /usr/local/bin/sharezone-server
USER sharezone
EXPOSE 8080
ENV SZ_BIND=0.0.0.0:8080
HEALTHCHECK --interval=60s --timeout=5s CMD ["/bin/bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/8080 && printf 'GET /health HTTP/1.0\\r\\n\\r\\n' >&3 && grep -q '\"ok\":true' <&3"]
ENTRYPOINT ["/usr/local/bin/sharezone-server"]
LABEL org.opencontainers.image.source="https://github.com/FlanderDev-NSFW/ShareZone" \
      org.opencontainers.image.description="ShareZone server: passes sealed messages between devices, knows nobody and stores nothing" \
      org.opencontainers.image.licenses="AGPL-3.0-only"
