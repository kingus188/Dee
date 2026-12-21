FROM rust:1-alpine AS build
RUN apk add --no-cache build-base
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY deploy/wechat/config.json ./deploy/wechat/config.json
RUN cargo test --locked --release -p dee-wechat && \
    cargo build --locked --release -p dee-wechat

FROM alpine:3.22
RUN apk add --no-cache ca-certificates && \
    addgroup -S bot && adduser -S -G bot bot && \
    mkdir -p /state /media && chown -R bot:bot /state /media
COPY --from=build /src/target/release/wx-bot /usr/local/bin/wx-bot
COPY deploy/wechat/config.json /etc/wx-bot/config.json
USER bot
ENTRYPOINT ["wx-bot"]
CMD ["--config", "/etc/wx-bot/config.json", "run"]
