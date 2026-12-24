# Only for MCP directories that start the server to list and check its tools.
# To use FLEX, run the Windows setup: Studio runs on Windows, not in a container.
FROM rust:1-slim-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked --bin robloxstudio-mcp

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3t64 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/robloxstudio-mcp /usr/local/bin/
ENTRYPOINT ["robloxstudio-mcp"]
