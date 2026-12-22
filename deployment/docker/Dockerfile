# ==============================================================================
# Doable — Multi-stage Dockerfile
# ==============================================================================
# Targets: api, ws, web, migrate
# Usage:   docker compose -f deployment/docker/docker-compose.yml up
#          docker compose -f deployment/docker/docker-compose.yml up postgres  (DB only)
# ==============================================================================

# --- Base ---
FROM node:22-slim AS base
ENV PNPM_HOME="/pnpm"
ENV PATH="$PNPM_HOME:$PATH"
# `curl` is shared by the final images that inherit from base (api/web).
# It backs the prod compose healthchecks and is the go-to for in-container
# debugging; node:22-slim ships without it.
RUN corepack enable pnpm && apt-get update && apt-get install -y --no-install-recommends tmux curl && rm -rf /var/lib/apt/lists/*
COPY deployment/docker/tmux-entrypoint.sh /usr/local/bin/tmux-entrypoint
RUN chmod +x /usr/local/bin/tmux-entrypoint
WORKDIR /app

# --- Dependencies ---
FROM base AS deps

# Copy workspace config + EVERY workspace package.json so `pnpm install` can
# resolve the full dependency graph. Must list each member of pnpm-workspace.yaml
# (apps/*, services/*, packages/*, mcp-servers/*) — pnpm fails at runtime with
# ERR_MODULE_NOT_FOUND if a workspace member is missing here. When adding a new
# workspace package, also add it below.
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY apps/web/package.json apps/web/
COPY services/api/package.json services/api/
COPY packages/db/package.json packages/db/
COPY packages/shared/package.json packages/shared/
COPY packages/dovault/package.json packages/dovault/
COPY packages/doable-sdk/package.json packages/doable-sdk/
# notebooklm/server is a workspace member (pnpm-workspace.yaml). Without
# its package.json in this stage, `pnpm install --frozen-lockfile` errors
# with "workspace package not found: notebooklm-mcp-server" and the whole
# build fails. Docker deploys don't spawn NLM (only bare-metal does — the
# notebooklm tmux window in start.sh), so we only need the resolution to
# succeed here; no build target for it below.
COPY mcp-servers/notebooklm/server/package.json mcp-servers/notebooklm/server/

# notebooklm-mcp-server's postinstall runs
# `playwright install chromium`, which would fetch ~180MB into the deps
# layer for a service the Docker path never spawns. Skip it to keep the
# image small; bare-metal server-setup.sh runs the postinstall unrestricted
# because bare-metal actually launches NLM.
ENV PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1

RUN --mount=type=cache,id=pnpm,target=/pnpm/store pnpm install --frozen-lockfile

# --- Build ---
FROM deps AS build

# Next.js bakes NEXT_PUBLIC_* into the client bundle at build time, which
# would normally lock a published image to one URL. To ship one generic image
# that works for any deployment, default the build args to placeholder strings
# that the web container's runtime entrypoint sed-replaces with real values on
# container start. Local source builds (via docker/docker-compose.yml) still
# pass real URLs as build args and override the placeholders — the runtime
# sed then finds nothing to replace (no-op, ~50ms).
ARG NEXT_PUBLIC_API_URL=__DOABLE_API_URL__
ARG NEXT_PUBLIC_WS_URL=__DOABLE_WS_URL__
ARG NEXT_PUBLIC_APP_URL=__DOABLE_APP_URL__
ENV NEXT_PUBLIC_API_URL=$NEXT_PUBLIC_API_URL
ENV NEXT_PUBLIC_WS_URL=$NEXT_PUBLIC_WS_URL
ENV NEXT_PUBLIC_APP_URL=$NEXT_PUBLIC_APP_URL

COPY . .

# Build packages that compile cleanly (dovault, web)
RUN pnpm --filter=dovault run build || true
RUN pnpm --filter=@doable/web run build

# --- API service ---
FROM base AS api
WORKDIR /app

# `chromium` takes the pictures of projects and makes PDFs. The one of the
# distribution always matches the architecture of the container. The other
# libraries are the same as in deployment/server-setup.sh.
RUN apt-get update && apt-get install -y --no-install-recommends \
    chromium \
    libatk1.0-0 libatk-bridge2.0-0 libcups2 libatspi2.0-0 \
    libxcomposite1 libxdamage1 libxfixes3 libxrandr2 \
    libgbm1 libcairo2 libpango-1.0-0 \
    libxshmfence1 libnspr4 libnss3 libdrm2 libxkbcommon0 \
    fonts-liberation \
    git \
    bubblewrap \
    unzip \
  && (apt-get install -y --no-install-recommends libasound2t64 \
      || apt-get install -y --no-install-recommends libasound2) \
  && rm -rf /var/lib/apt/lists/*
# `git` is required by FileManager (per-project init / version history).
# `bubblewrap` is the user-namespace jail used by services/api/src/sandbox/
# orchestrator.ts (jailedSpawn) to confine AI-spawned subprocesses
# (install_package, vite, node) to the per-project directory tree. Without
# it the orchestrator falls back to a plain spawn that runs with the full
# api container privileges — DOABLE_HARDENING_LEVEL is effectively ignored.

COPY --from=build --chown=node:node /app .
# The builtin MCP Apps, started by the api over stdio.
COPY --from=rust /out/rigo-mcp /out/rigo-api /usr/local/bin/

# BUG-R26-013: Create the volume mount points + symlink BEFORE the volume mount
# happens at runtime. Without these explicit mkdirs the directories don't exist
# in the image (the build stage never creates them), so docker compose creates
# them on first volume mount with root:root ownership — and USER node then hits
# EACCES on every mkdir/write under /app/projects (PROJECTS_ROOT=./projects).
# Pre-creating the dirs with node ownership in the image lets docker preserve
# that ownership when it copies the (empty) dir contents into the volume on
# first up.
#
# /data/sites is the SITES_DIR volume the deploy adapters write published
# static sites into (path publish topology). Same root:root-on-first-mount
# trap — pre-create it node-owned so the doable_sites volume initialises
# writable by USER node.
RUN mkdir -p /app/services/api/projects /app/services/api/thumbnails /data/sites \
  && chown -R node:node /app/services/api/projects /app/services/api/thumbnails /data/sites \
  && ln -sf services/api/projects /app/projects \
  && ln -sf services/api/thumbnails /app/thumbnails \
  && chown -h node:node /app/projects /app/thumbnails

USER node
ENV PUPPETEER_EXECUTABLE_PATH=/usr/bin/chromium
RUN /usr/bin/chromium --headless=new --no-sandbox --disable-gpu --version \
  || echo "[api-image] Chromium smoke test failed — thumbnails will be unavailable"

EXPOSE 4000
ENTRYPOINT ["tmux-entrypoint"]
# rigo-api serves port 4000 and runs the Node API behind it.
CMD ["api", "rigo-api", "--", "npx", "tsx", "services/api/src/index.ts"]

# --- Rust services ---
FROM rust:1.97-slim-bookworm AS rust
# For the client of the AI runtime, which wants to be linked with the system's.
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev \
  && rm -rf /var/lib/apt/lists/*
ENV OPENSSL_STATIC=0 OPENSSL_NO_VENDOR=1
WORKDIR /src
COPY Cargo.toml Cargo.lock clippy.toml ./
COPY crates crates
# Included in rigo-api.
COPY packages/shared/src/ai/providers.json packages/shared/src/ai/
COPY services/api/templates services/api/templates
COPY services/api/src/integrations/registry.json services/api/src/integrations/
RUN --mount=type=cache,id=cargo,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-target,target=/src/target \
  cargo build --release --locked -p rigo-ws -p rigo-mcp -p rigo-api \
  && install -D -t /out target/release/rigo-ws target/release/rigo-mcp target/release/rigo-api

# --- WebSocket service ---
FROM debian:bookworm-slim AS ws
# `curl` backs the compose healthchecks.
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates curl \
  && rm -rf /var/lib/apt/lists/*
# Same uid as the Node images, so volumes written by the earlier version stay
# writable. Both mount points in use exist beforehand, or Docker would create
# them owned by root and every save would fail.
RUN useradd --uid 1000 --create-home doable \
  && install -d -o doable -g doable /app /app/projects /app/services/ws/projects
COPY --from=rust /out/rigo-ws /usr/local/bin/rigo-ws
WORKDIR /app
USER doable
ENV WS_HOST=0.0.0.0
EXPOSE 4001
CMD ["rigo-ws"]

# --- Web (Next.js standalone) ---
FROM base AS web
WORKDIR /app
COPY --from=build --chown=node:node /app/apps/web/.next/standalone ./
COPY --from=build --chown=node:node /app/apps/web/.next/static ./apps/web/.next/static
# Runtime placeholder rewriter — replaces __DOABLE_*_URL__ placeholders
# baked at build time with the operator's actual NEXT_PUBLIC_* values from
# container env. Lets one image work for any deployment URL.
COPY deployment/docker/web-runtime-entrypoint.sh /usr/local/bin/web-runtime-entrypoint
RUN chmod +x /usr/local/bin/web-runtime-entrypoint
USER node
EXPOSE 3000
ENTRYPOINT ["web-runtime-entrypoint"]
CMD ["tmux-entrypoint", "web", "node", "apps/web/server.js"]

# --- Migration runner ---
FROM debian:bookworm-slim AS migrate
RUN apt-get update && apt-get install -y --no-install-recommends libssl3 && rm -rf /var/lib/apt/lists/*
RUN useradd --uid 1000 --create-home doable
COPY --from=rust /out/rigo-api /usr/local/bin/rigo-api
WORKDIR /app
COPY packages/db/migrations migrations/shared
COPY services/api/src/db/migrations migrations/api
USER doable
CMD ["rigo-api", "migrate", "migrations/shared", "migrations/api"]
