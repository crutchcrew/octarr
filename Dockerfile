# The Bun version comes from `packageManager` in the root package.json, as in CI:
#   docker build --build-arg BUN_VERSION="$(jq -r '.packageManager | sub("^bun@"; "")' package.json)" .
ARG BUN_VERSION

# ---------- build stage ----------
FROM oven/bun:${BUN_VERSION}-alpine AS build

# Bun workspace: the root lockfile covers every package, so the root and each workspace
# package.json must be present for a frozen install.
WORKDIR /app

COPY package.json bun.lock bunfig.toml ./
COPY packages/app/package.json packages/app/package.json
COPY packages/ui/package.json packages/ui/package.json
# The root package (`octarr`) is installed too: its devDependencies hold the Astro compiler the
# build runs on.
RUN bun install --frozen-lockfile --ignore-scripts --filter octarr --filter @octarr/app

COPY packages/ui packages/ui
COPY packages/app packages/app

WORKDIR /app/packages/app
RUN bun --bun astro build

# ---------- runtime stage ----------
FROM oven/bun:${BUN_VERSION}-alpine AS runtime

# tini runs as PID 1: it forwards signals to the server and reaps zombies. It comes first, so a
# rebuild of the app reuses this layer.
RUN apk add --no-cache tini

# A fixed, numeric user: a volume keeps its owner across image updates, and an orchestrator can
# check that the image doesn't run as root. /data is created before VOLUME so a new volume takes
# its owner.
RUN addgroup -S -g 10001 octarr && \
    adduser -S -u 10001 -G octarr -H -h /nonexistent octarr && \
    mkdir -p /data && chown octarr:octarr /data

WORKDIR /app

# Only the production dependencies of the app package. Bun's download cache stays out of the layer.
COPY package.json bun.lock bunfig.toml ./
COPY packages/app/package.json packages/app/package.json
COPY packages/ui/package.json packages/ui/package.json
RUN bun install --frozen-lockfile --production --ignore-scripts --filter @octarr/app && \
    rm -rf /root/.bun

WORKDIR /app/packages/app

# The built server holds the pages, the components and the SQL migrations. The start wrapper
# bridges OCTARR_HOST and OCTARR_PORT to it and makes the first request.
COPY --from=build /app/packages/app/dist ./dist
COPY packages/app/src/start.ts ./src/start.ts
COPY LICENSE /app/LICENSE

USER 10001:10001

# /data holds the SQLite database; mount a volume here for persistence
VOLUME /data

ENV NODE_ENV=production
ENV OCTARR_DATA_DIR=/data
ENV OCTARR_HOST=0.0.0.0
# SQLite spills large sorts, index builds and VACUUM into temporary files. On a read-only root
# filesystem /data is the only place that takes them.
ENV SQLITE_TMPDIR=/data
# No OCTARR_PORT: the server listens on 7575 unless it is set, or a platform sets PORT

EXPOSE 7575

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD wget -q -O /dev/null "http://127.0.0.1:${OCTARR_PORT:-${PORT:-7575}}/healthz" || exit 1

# The base image's labels describe Bun. The release workflow fills in the last three; any other
# build leaves them empty instead of claiming Bun's.
LABEL org.opencontainers.image.title="octarr" \
      org.opencontainers.image.description="octarr: one place to rule your *arr stack" \
      org.opencontainers.image.url="https://github.com/crutchcrew/octarr" \
      org.opencontainers.image.source="https://github.com/crutchcrew/octarr" \
      org.opencontainers.image.licenses="AGPL-3.0-only" \
      org.opencontainers.image.version="" \
      org.opencontainers.image.revision="" \
      org.opencontainers.image.created=""

ENTRYPOINT ["/sbin/tini", "--"]
CMD ["bun", "src/start.ts"]
