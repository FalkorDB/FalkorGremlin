#!/usr/bin/env bash
# Measures the latency and memory of the database under concurrent Gremlin load, on a server of its own.
# The README describes the settings. Takes about a minute after the build.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
MODULE="$ROOT/target/release/libfalkorgremlin_module.so"
export FALKORGREMLIN_BENCHMARK_IMAGE=${FALKORGREMLIN_IMAGE:-falkordb/falkordb:6.4.2@sha256:3a6c93812690b582ce53557111b00511f678c7a00537c2b3743d11635b1e86e6}
export FALKORGREMLIN_TEST_VALKEY_PORT=${FALKORGREMLIN_BENCHMARK_VALKEY_PORT:-15379}
export FALKORGREMLIN_TEST_GREMLIN_PORT=${FALKORGREMLIN_BENCHMARK_GREMLIN_PORT:-17182}
export FALKORGREMLIN_BENCHMARK_TIMEOUT_MS=${FALKORGREMLIN_BENCHMARK_TIMEOUT_MS:-5000}
export FALKORGREMLIN_BENCHMARK_CONTAINER="falkorgremlin-benchmark-$$"
TEMP_DIR=$(mktemp -d)

cleanup() {
  docker stop "$FALKORGREMLIN_BENCHMARK_CONTAINER" >/dev/null 2>&1 || true
  rm -rf "$TEMP_DIR"
}
trap cleanup EXIT

cargo build --locked --release --manifest-path "$ROOT/Cargo.toml" -p falkorgremlin-module
for port in "$FALKORGREMLIN_TEST_GREMLIN_PORT" "$FALKORGREMLIN_TEST_VALKEY_PORT"; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "Port $port is already in use" >&2
    exit 1
  fi
done
server_args="--bind 127.0.0.1 --port $FALKORGREMLIN_TEST_VALKEY_PORT --requirepass secret"
docker run --detach --rm --name "$FALKORGREMLIN_BENCHMARK_CONTAINER" --network host -e BROWSER=0 \
  -e "VALKEY_ARGS=$server_args" -e "REDIS_ARGS=$server_args" \
  -e "FALKORDB_ARGS=RESULTSET_SIZE -1 --loadmodule /tmp/libfalkorgremlin_module.so port $FALKORGREMLIN_TEST_GREMLIN_PORT valkey-port $FALKORGREMLIN_TEST_VALKEY_PORT query-timeout-ms $FALKORGREMLIN_BENCHMARK_TIMEOUT_MS" \
  -v "$MODULE:/tmp/libfalkorgremlin_module.so:ro" "$FALKORGREMLIN_BENCHMARK_IMAGE" >/dev/null
for _ in $(seq 120); do
  docker logs "$FALKORGREMLIN_BENCHMARK_CONTAINER" 2>&1 \
    | grep -q "FalkorGremlin is listening on 127.0.0.1:$FALKORGREMLIN_TEST_GREMLIN_PORT" && break
  sleep 0.25
done

python3 -m venv "$TEMP_DIR/python"
"$TEMP_DIR/python/bin/pip" install --quiet -r "$ROOT/tests/integration/requirements.txt"
"$TEMP_DIR/python/bin/python" "$ROOT/tests/benchmark/benchmark.py"
