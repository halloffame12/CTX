FROM ubuntu:24.04

RUN apt-get update && apt-get install -y nodejs npm && rm -rf /var/lib/apt/lists/*

# CTX is distributed as the ctxai-cli npm package and launched over stdio
# (see server.json). This image mirrors that launch command so Glama (and any
# containerized MCP client) can build and introspect the server reproducibly.
ENTRYPOINT ["npx"]
CMD ["-y", "ctxai-cli", "mcp"]
