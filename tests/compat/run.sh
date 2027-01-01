#!/usr/bin/env bash
# Runs the upstream TinkerPop 3.8 Gherkin suite against a temporary FalkorDB + FalkorGremlin and compares every
# scenario's status and failure category with tests/compat/capability-matrix.tsv.
#
#   tests/compat/run.sh                    # every upstream feature file (what CI runs)
#   tests/compat/run.sh --features FILE    # only the feature files listed in FILE, one per line
#   tests/compat/run.sh --update           # regenerate the matrix TSV and docs/compatibility-matrix.md
set -euo pipefail

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
COMPAT="$ROOT/tests/compat"
MODULE="$ROOT/target/release/libfalkorgremlin_module.so"
# CI also runs this with FalkorDB 6.4.2 on Redis.
IMAGE=${FALKORGREMLIN_IMAGE:-falkordb/falkordb:6.4.2@sha256:3a6c93812690b582ce53557111b00511f678c7a00537c2b3743d11635b1e86e6}
VALKEY_PORT=${FALKORGREMLIN_TEST_VALKEY_PORT:-17379}
GREMLIN_PORT=${FALKORGREMLIN_TEST_GREMLIN_PORT:-19182}
OUT_DIR=${FALKORGREMLIN_COMPAT_OUT:-$ROOT/target/compat}
CONTAINER="falkorgremlin-compat-$$"

SCOPE=(--all)
UPDATE=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --features)
      [[ $# -ge 2 ]] || { echo "--features requires a file" >&2; exit 2; }
      SCOPE=(--features "$(CDPATH= cd -- "$(dirname -- "$2")" && pwd)/$(basename -- "$2")")
      shift
      ;;
    --update) UPDATE=(--update --markdown "$ROOT/docs/compatibility-matrix.md") ;;
    *) echo "usage: $0 [--features FILE] [--update]" >&2; exit 2 ;;
  esac
  shift
done

cleanup() {
  docker stop "$CONTAINER" >/dev/null 2>&1 || true
}
trap cleanup EXIT

mkdir -p "$OUT_DIR"
OUT_DIR=$(CDPATH= cd -- "$OUT_DIR" && pwd)
cargo build --locked --release --manifest-path "$ROOT/Cargo.toml" -p falkorgremlin-module
for port in "$GREMLIN_PORT" "$VALKEY_PORT"; do
  # With host networking, tests would otherwise run against, and modify, whatever is listening.
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "Port $port is already in use" >&2
    exit 1
  fi
done
# Some scenarios count millions of walks, which takes about as long as the default timeout.
docker run --detach --rm --name "$CONTAINER" --network host \
  -e "VALKEY_ARGS=--bind 127.0.0.1 --port $VALKEY_PORT --requirepass secret" \
  -e "REDIS_ARGS=--bind 127.0.0.1 --port $VALKEY_PORT --requirepass secret" \
  -e "FALKORDB_ARGS=--loadmodule /tmp/libfalkorgremlin_module.so graph social port $GREMLIN_PORT valkey-port $VALKEY_PORT allow-writes true allow-drop-all true query-timeout-ms 20000" \
  -v "$MODULE:/tmp/libfalkorgremlin_module.so:ro" \
  "$IMAGE" >/dev/null

FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" python3 - <<'PY'
import os
import socket
import time

ports = [
    int(os.environ["FALKORGREMLIN_TEST_GREMLIN_PORT"]),
    int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]),
]
deadline = time.monotonic() + 60
while time.monotonic() < deadline:
    try:
        for port in ports:
            with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                pass
        break
    except OSError:
        time.sleep(0.25)
else:
    raise SystemExit("Valkey or FalkorGremlin did not become ready")
PY
if [[ $(docker inspect --format '{{.State.Running}}' "$CONTAINER" 2>/dev/null) != true ]]; then
  echo "The test container exited during startup" >&2
  exit 1
fi

mvn -q -f "$COMPAT/pom.xml" test dependency:build-classpath -Dmdep.outputFile="$OUT_DIR/classpath"
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
FALKORGREMLIN_TEST_PASSWORD=secret \
FALKORGREMLIN_TEST_GRAPH=social \
java --add-opens java.base/java.lang=ALL-UNNAMED --add-opens java.base/java.util.concurrent.atomic=ALL-UNNAMED -cp "$COMPAT/target/classes:$(cat "$OUT_DIR/classpath")" org.falkordb.gremlin.compat.CompatMain \
  --baseline "$COMPAT/capability-matrix.tsv" \
  --results "$OUT_DIR/results.tsv" \
  --log "$OUT_DIR/cucumber.log" \
  "${SCOPE[@]}" ${UPDATE[@]+"${UPDATE[@]}"}
