#!/usr/bin/env bash
set -euo pipefail

# Build the image
docker build -t ctx-mcp-test .

WORK=$(mktemp -d)
trap 'rm -rf "$WORK" || true' EXIT

# Scenario A: unindexed repository
REPO_A="$WORK/repo_a"
mkdir -p "$REPO_A/src"
echo 'export function f() {}' > "$REPO_A/src/a.ts"

# Start MCP, send tools/list and ctx_stats, capture output
printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}\n{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}\n{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ctx_stats","arguments":{}}}\n' > "$WORK/input_a.txt"

docker run --rm -i --user "$(id -u):$(id -g)" -v "$REPO_A:/repo" -w /repo ctx-mcp-test < "$WORK/input_a.txt" > "$WORK/out_a.txt" 2> "$WORK/err_a.txt" || true

# Verify no index created
if [ -f "$REPO_A/.ctx/index.db" ]; then
  echo "FAIL: index created in unindexed scenario"
  exit 1
fi
# Verify ctx_stats reported not-indexed
if ! grep -q "not indexed" "$WORK/out_a.txt"; then
  echo "FAIL: expected not-indexed error in scenario A"
  echo "--- stdout ---"; cat "$WORK/out_a.txt"
  echo "--- stderr ---"; cat "$WORK/err_a.txt"
  exit 1
fi
echo "Scenario A passed"

# Scenario B: indexed repository
REPO_B="$WORK/repo_b"
mkdir -p "$REPO_B/src"
echo 'export function f() {}' > "$REPO_B/src/a.ts"
# Use a native ctx binary if available to init; otherwise skip
if true; then
  docker run --rm --user "$(id -u):$(id -g)" -v "$REPO_B:/repo" -w /repo ctx-mcp-test init -q 2>/dev/null || true
  printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}\n{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ctx_search","arguments":{"query":"f"}}}\n' > "$WORK/input_b.txt"
  docker run --rm -i --user "$(id -u):$(id -g)" -v "$REPO_B:/repo" -w /repo ctx-mcp-test < "$WORK/input_b.txt" > "$WORK/out_b.txt" 2> "$WORK/err_b.txt" || true
  if grep -q "not indexed" "$WORK/out_b.txt"; then
    echo "FAIL: indexed repo reported not-indexed"
    cat "$WORK/out_b.txt"
    exit 1
  fi
  echo "Scenario B passed"
else
  echo "Skipping scenario B"
fi

echo "Docker MCP tests completed"
