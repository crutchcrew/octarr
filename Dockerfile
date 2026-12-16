# The Bun version comes from `packageManager` in the root package.json and the Rust version from
# the pin in engine/rust-toolchain.toml, as in CI:
#   docker build \
#     --build-arg BUN_VERSION="$(jq -r '.packageManager | sub("^bun@"; "")' package.json)" \
#     --build-arg RUST_VERSION="$(sed -n 's/^channel = "\(.*\)"$/\1/p' engine/rust-toolchain.toml)" .
ARG BUN_VERSION
ARG RUST_VERSION

# ---------- app build stage ----------
FROM oven/bun:${BUN_VERSION}-alpine AS build

# Bun workspace: the root lockfile covers every package, so the root and each workspace
# package.json must be present for a frozen install.
WORKDIR /app

COPY package.json bun.lock bunfig.toml ./
COPY apps/downloads/package.json apps/downloads/package.json
COPY apps/healer/package.json apps/healer/package.json
COPY apps/host/package.json apps/host/package.json
COPY packages/core/package.json packages/core/package.json
COPY packages/ui/package.json packages/ui/package.json
# The root package (`octarr`) is installed too: its devDependencies hold the Astro compiler the
# build runs on.
RUN bun install --frozen-lockfile --ignore-scripts --filter octarr --filter @octarr/host

COPY packages/ui packages/ui
COPY packages/core packages/core
COPY apps/downloads apps/downloads
COPY apps/healer apps/healer
COPY apps/host apps/host

WORKDIR /app/apps/host
RUN bun --bun astro build

# ---------- engine manifests stage ----------
# The engine's workspace with every source file replaced by an empty one: the manifests, the
# lockfile and cargo's own configuration, when there is one. The engine build stage builds the
# dependencies from this, so their layer changes only when one of those files does. Every crate's
# manifest is here, because the lockfile covers the whole workspace.
FROM rust:${RUST_VERSION}-alpine AS engine-manifests

WORKDIR /engine

COPY engine .
RUN find . -type f ! -name Cargo.toml ! -name Cargo.lock ! -path './.cargo/*' -delete && \
    find . -mindepth 1 -type d -empty -delete && \
    for crate in crates/*/; do mkdir "${crate}src" && : > "${crate}src/lib.rs"; done && \
    rm crates/octarr-engine/src/lib.rs && \
    echo 'fn main() {}' > crates/octarr-engine/src/main.rs

# ---------- engine build stage ----------
# The `octarr` binary (engine/README.md), linked statically against musl. It is built natively for
# each target platform, so a multi-platform build needs no cross toolchain.
FROM rust:${RUST_VERSION}-alpine AS engine

WORKDIR /engine

# The image's compiler must be the one the workspace pins. The file goes outside the workspace:
# inside it, rustup would fetch the pin's linters before the first build.
COPY engine/rust-toolchain.toml /tmp/rust-toolchain.toml
RUN pinned=$(sed -n 's/^channel = "\(.*\)"$/\1/p' /tmp/rust-toolchain.toml) && \
    found=$(rustc --version | cut -d ' ' -f 2) && \
    if [ "$found" != "$pinned" ]; then \
      echo "RUST_VERSION is $found, but engine/rust-toolchain.toml pins $pinned" >&2; exit 1; \
    fi

# The dependencies first, in a layer of their own, so a change to the sources doesn't rebuild them.
# Only what the binary needs is built: a crate that is in the workspace for the tests alone, such
# as the mock apps, is never compiled.
COPY --from=engine-manifests /engine .
RUN cargo build --release --locked -p octarr-engine --bin octarr

COPY engine/crates crates
# COPY keeps the sources' modification times, which can be older than the build above, and cargo
# would then take the empty crates for current. The last step proves the binary is the real one:
# it must print its banner, which the empty `main` it would otherwise be does not.
RUN find crates -name '*.rs' -exec touch {} + && \
    cargo build --release --locked -p octarr-engine --bin octarr && \
    ./target/release/octarr --version | grep -Ex 'octarr [0-9]+\.[0-9]+\.[0-9]+.*'

# ---------- runtime stage ----------
FROM oven/bun:${BUN_VERSION}-alpine AS runtime

# tini runs as PID 1: it forwards signals to the engine and reaps zombies. tzdata gives the
# digest's OCTARR_NOTIFY_TIMEZONE its zone names. They come first, so a rebuild of the app or the
# engine reuses this layer.
RUN apk add --no-cache tini tzdata

# A fixed, numeric user: a volume keeps its owner across image updates, and an orchestrator can
# check that the image doesn't run as root. /data is created before VOLUME so a new volume takes
# its owner.
RUN addgroup -S -g 10001 octarr && \
    adduser -S -u 10001 -G octarr -H -h /nonexistent octarr && \
    mkdir -p /data && chown octarr:octarr /data

WORKDIR /app

# Only the production dependencies of the app package: the few packages the built server imports
# at run time. Astro, the components and the rest of the build's tooling are devDependencies and
# stay in the build stage. Bun's download cache stays out of the layer.
COPY package.json bun.lock bunfig.toml ./
COPY apps/downloads/package.json apps/downloads/package.json
COPY apps/healer/package.json apps/healer/package.json
COPY apps/host/package.json apps/host/package.json
COPY packages/core/package.json packages/core/package.json
COPY packages/ui/package.json packages/ui/package.json
RUN bun install --frozen-lockfile --production --ignore-scripts --filter @octarr/host && \
    rm -rf /root/.bun

WORKDIR /app/apps/host

# The built server holds the pages and the components of the host and every mounted app. The start
# wrapper bridges OCTARR_HOST and OCTARR_PORT to it and makes the first request, with the engine's
# secret. It imports `@octarr/core/server/engine`, which imports `engine-answers.ts`. A test
# (`src/start.spec.ts`) holds this list to what `start.ts` loads.
COPY --from=build /app/apps/host/dist ./dist
COPY apps/host/src/start.ts ./src/start.ts
COPY packages/core/src/server/engine.ts /app/packages/core/src/server/engine.ts
COPY packages/core/src/server/engine-answers.ts /app/packages/core/src/server/engine-answers.ts
COPY LICENSE /app/LICENSE
# The front door, last: a change to the engine rebuilds only this layer
COPY --from=engine /engine/target/release/octarr /usr/local/bin/octarr

USER 10001:10001

# /data holds the SQLite database and its backups; mount a volume here for persistence
VOLUME /data

ENV NODE_ENV=production
ENV OCTARR_DATA_DIR=/data
ENV OCTARR_HOST=0.0.0.0
# The apps, declared in *.toml files. Mount a folder here read-only; without one octarr runs with
# no apps and its pages say how to add them
ENV OCTARR_CONFIG_DIR=/config
# Where the engine runs `bun src/start.ts`, on 127.0.0.1:OCTARR_WEB_PORT (7576 unless it is set)
ENV OCTARR_WEB_DIR=/app/apps/host
# SQLite spills large sorts, index builds and VACUUM into temporary files. On a read-only root
# filesystem /data is the only place that takes them.
ENV SQLITE_TMPDIR=/data
# No OCTARR_PORT: the engine listens on 7575 unless it is set

EXPOSE 7575

# The engine asks itself for /healthz over loopback, on the port it was configured with. A runtime
# that knows the start interval (Docker Engine 25 and later) asks every 2 s while the container
# starts, so it is healthy as soon as the engine listens. The others take the 30 s interval.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --start-interval=2s --retries=3 \
  CMD ["octarr", "healthcheck"]

# The engine drains on SIGTERM for up to 28 s (engine/README.md, Shutdown), longer than the 10 s
# most runtimes wait before they kill: stop the container with a grace period of 30 s, as
# compose.yaml does.
STOPSIGNAL SIGTERM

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
CMD ["octarr"]
