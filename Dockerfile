FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release

FROM debian:stable-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/jira-test-assistant /usr/local/bin/
ENV BIND=0.0.0.0:8787 DB_PATH=/data/assistant.db
VOLUME /data
EXPOSE 8787
CMD ["jira-test-assistant"]
