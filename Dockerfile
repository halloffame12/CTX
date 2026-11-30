# Multi-stage build: compile CTX from source so the image always ships the
# current binary (the npm launcher can lag behind the repository).
FROM rust:1.85-slim AS builder
WORKDIR /src
COPY . .
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/ctx /usr/local/bin/ctx
ENTRYPOINT ["ctx"]
CMD ["mcp"]