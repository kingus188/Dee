FROM node:22-slim AS build
RUN corepack enable
WORKDIR /app
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY packages/contracts/package.json ./packages/contracts/
COPY packages/runtime/package.json ./packages/runtime/
COPY packages/features/package.json ./packages/features/
COPY packages/channel-wechat/package.json ./packages/channel-wechat/
COPY apps/server/package.json ./apps/server/
COPY apps/web/package.json ./apps/web/
COPY apps/desktop/package.json ./apps/desktop/
RUN ELECTRON_SKIP_BINARY_DOWNLOAD=1 pnpm install --frozen-lockfile
COPY tsconfig.json tsconfig.base.json ./
COPY packages ./packages
COPY apps ./apps
COPY tests ./tests
COPY scripts ./scripts
RUN pnpm --filter @assistant/web run build
RUN cp "$(find node_modules/.pnpm -path '*/vendor/*/bin/codex' -type f -print -quit)" /tmp/codex && /tmp/codex --version

FROM rust:1-bookworm AS native
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p dee-server -p dee-web

FROM debian:bookworm-slim AS web
WORKDIR /app
COPY --from=native /app/target/release/dee-web /usr/local/bin/
COPY --from=build /app/apps/web/dist ./apps/web/dist
ENV WEB_HOST=0.0.0.0 WEB_PORT=8080
USER 1000:1000
EXPOSE 8080
CMD ["dee-web"]

FROM debian:bookworm-slim AS server
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git poppler-utils unzip xsltproc \
    && rm -rf /var/lib/apt/lists/* && mkdir -p /data && chown 1000:1000 /data
WORKDIR /app
COPY --from=build /tmp/codex /usr/local/bin/
COPY --from=build /app/apps/server/node_modules/@openai/codex-sdk/LICENSE /usr/share/doc/codex/LICENSE
COPY --from=native /app/target/release/dee-server /usr/local/bin/
COPY --from=build /app/apps/web/dist ./apps/web/dist
ENV NODE_ENV=production DATA_DIR=/data PORT=3000
USER 1000:1000
EXPOSE 3000
CMD ["dee-server"]
