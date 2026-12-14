# Stage 1: Build the React 19 + Vite browser SPA (Node.js is used strictly at build time).
FROM node:24-bookworm-slim AS frontend-build
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY tsconfig.json vite.config.ts index.html ./
COPY shared-data ./shared-data
COPY shared ./shared
COPY frontend ./frontend
COPY public ./public
COPY docs/guide ./docs/guide
COPY docs/images ./docs/images
COPY docs/onboarding ./docs/onboarding
ARG VITE_OUTPOST_MAC_ARM64_INSTALLER
RUN npx tsc --noEmit && npm run build:client

# Stage 2: Compile the single-binary Rust server with the Vite SPA embedded via rust-embed.
# Debian Trixie ships GCC 14 libstdc++, matching static ort-sys (ONNX Runtime) prebuilt archives.
FROM rust:1-trixie AS server-build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY mobile ./mobile
COPY shared-data ./shared-data
COPY desktop/Cargo.toml desktop/build.rs ./desktop/
COPY desktop/native ./desktop/native
COPY desktop/all-in-one ./desktop/all-in-one
COPY desktop/tests ./desktop/tests
COPY frontend/gateway-admin ./frontend/gateway-admin
COPY public/outpost.svg ./public/outpost.svg
COPY --from=frontend-build /app/dist/client ./dist/client
COPY --from=frontend-build /app/dist/audit ./dist/audit
RUN cargo build --release --locked -p outpost-server --features embed-client

# Stage 3: Minimal single-binary runtime image (zero Node.js, zero Bun, zero node_modules).
FROM debian:trixie-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl libstdc++6 openssh-client \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 outpost \
    && useradd --uid 1000 --gid 1000 --create-home --shell /bin/sh outpost \
    && mkdir -p /state/outpost && chown -R outpost:outpost /state
COPY --from=server-build /app/target/release/outpost-server /usr/local/bin/outpost-server
LABEL org.opencontainers.image.source="https://github.com/KevinWang15/outpost" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.description="Outpost: persistent AI coding sessions with web and desktop terminals"
ENV OUTPOST_MODE=hosted HOST=0.0.0.0 PORT=3000 OUTPOST_DATA_DIR=/state/outpost
USER outpost
WORKDIR /state
EXPOSE 3000
CMD ["/usr/local/bin/outpost-server"]
