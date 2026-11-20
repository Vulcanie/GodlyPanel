# Headless GodlyPanel (ADR-016): the stack tarball's contents, run by godlystack. Build the payload first:
#   npm run build:ui && (cd rust && cargo build --release -p godlyd -p gp-shell-core -p gp-update) && node scripts/stage-app.mjs
# then:  docker build -t godlypanel .   and run:  docker run -p 8765:8765 -v gp-data:/data godlypanel
FROM debian:12-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates procps lib32gcc-s1 curl && rm -rf /var/lib/apt/lists/* \
 && useradd --system --create-home --home-dir /data --shell /usr/sbin/nologin godlypanel
COPY dist/stage/ /opt/godlypanel/
ENV GHP_DATA_DIR=/data GHP_SECRETS_DIR=/data-secrets NODE_ENV=production
RUN mkdir -p /data /data-secrets && chown godlypanel:godlypanel /data /data-secrets
USER godlypanel
EXPOSE 8765
VOLUME ["/data", "/data-secrets"]
HEALTHCHECK --interval=30s --timeout=5s CMD curl -fsS http://127.0.0.1:8765/ || exit 1
ENTRYPOINT ["/opt/godlypanel/bin/godlystack", "--service", "--stack", "node"]
