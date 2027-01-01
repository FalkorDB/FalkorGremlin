#!/usr/bin/env bash
# Loads a module file into the oldest supported FalkorDB and runs the Java and Python application checks.
# Usage: packaging/test-minimum-version.sh MODULE. Needs Docker with host networking, redis-cli, Maven, a JDK, and
# gremlinpython.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
MODULE=$(realpath "$1")
# Must be the version of MIN_FALKORDB_VERSION in module/src/lib.rs, which is checked below.
IMAGE=falkordb/falkordb:6.4.0@sha256:581f33b16b77e4eaf07ad5c862c470d02bd53113b06aad9b8030620e730d8977
VALKEY_PORT=${FALKORGREMLIN_TEST_VALKEY_PORT:-16379}
export FALKORGREMLIN_TEST_GREMLIN_PORT=${FALKORGREMLIN_TEST_GREMLIN_PORT:-18182}
CONTAINER="falkorgremlin-minimum-$$"
TEMP_DIR=$(mktemp -d)
trap 'docker stop "$CONTAINER" >/dev/null 2>&1 || true; rm -rf "$TEMP_DIR"' EXIT

for port in "$VALKEY_PORT" "$FALKORGREMLIN_TEST_GREMLIN_PORT"; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "Port $port is already in use" >&2
    exit 1
  fi
done
docker run --detach --rm --name "$CONTAINER" --network host -e BROWSER=0 \
  -e "VALKEY_ARGS=--bind 127.0.0.1 --port $VALKEY_PORT --requirepass secret" \
  -e "FALKORDB_ARGS=--loadmodule /tmp/libfalkorgremlin_module.so graph social port $FALKORGREMLIN_TEST_GREMLIN_PORT valkey-port $VALKEY_PORT allow-writes true" \
  -v "$MODULE:/tmp/libfalkorgremlin_module.so:ro" "$IMAGE" >/dev/null
for _ in $(seq 120); do
  docker logs "$CONTAINER" 2>&1 | grep -q "FalkorGremlin is listening on 127.0.0.1:$FALKORGREMLIN_TEST_GREMLIN_PORT" && break
  sleep 0.25
done

expected=$(sed -n 's/^const MIN_FALKORDB_VERSION: i64 = \([0-9_]*\);$/\1/p' "$ROOT/module/src/lib.rs" | tr -d _)
loaded=$(redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning --json MODULE LIST \
  | python3 -c 'import json, sys; print(next(m["ver"] for m in json.load(sys.stdin) if m["name"] == "graph"))')
if [[ -z $expected || $loaded != "$expected" ]]; then
  echo "The image has FalkorDB $loaded, but the oldest supported version is $expected" >&2
  exit 1
fi

"$ROOT/tests/integration/seed.sh" "$VALKEY_PORT"
python3 "$ROOT/tests/integration/python/application_check.py"
mvn -q -f "$ROOT/tests/integration/java/pom.xml" compile dependency:build-classpath \
  -Dmdep.outputFile="$TEMP_DIR/java-classpath"
java -cp "$ROOT/tests/integration/java/target/classes:$(cat "$TEMP_DIR/java-classpath")" \
  org.falkordb.gremlin.ApplicationCheck
echo "The module works with FalkorDB $loaded"
