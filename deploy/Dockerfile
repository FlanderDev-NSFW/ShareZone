# Runtime image for a prebuilt binary (see tools/build-server-pi.sh). Built on the Pi.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home /data sharezone && mkdir -p /data && chown sharezone /data
COPY --chmod=755 bin/sharezone-server /usr/local/bin/sharezone-server
USER sharezone
VOLUME /data
EXPOSE 8080
ENV SZ_BIND=0.0.0.0:8080 SZ_DB=/data/sharezone.db SZ_SETUP_INVITE_FILE=/data/setup-invite.txt
HEALTHCHECK --interval=60s --timeout=5s CMD ["/bin/bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/8080 && printf 'GET /api/v1/health HTTP/1.0\\r\\n\\r\\n' >&3 && grep -q '\"ok\":true' <&3"]
ENTRYPOINT ["/usr/local/bin/sharezone-server"]
