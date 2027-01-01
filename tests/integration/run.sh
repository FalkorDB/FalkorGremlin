#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
MODULE="$ROOT/target/release/libfalkorgremlin_module.so"
# CI also runs this with FalkorDB 6.4.2 on Redis.
IMAGE=${FALKORGREMLIN_IMAGE:-falkordb/falkordb:6.4.2@sha256:3a6c93812690b582ce53557111b00511f678c7a00537c2b3743d11635b1e86e6}
VALKEY_PORT=${FALKORGREMLIN_TEST_VALKEY_PORT:-16379}
GREMLIN_PORT=${FALKORGREMLIN_TEST_GREMLIN_PORT:-18182}
TLS_PORT=${FALKORGREMLIN_TEST_TLS_PORT:-18183}
CONTAINER="falkorgremlin-integration-$$"
# Under the repository, because Docker must be able to mount it.
TLS_DIR="$ROOT/target/tls-$$"
TEMP_DIR=$(mktemp -d)

cleanup() {
  docker stop "$CONTAINER" "$CONTAINER-tls" >/dev/null 2>&1 || true
  # The cluster check uses the files below and cleans up after itself.
  [[ -z ${CLUSTER_CHECK:-} ]] || wait "$CLUSTER_CHECK" 2>/dev/null || true
  rm -rf "$TEMP_DIR" "$TLS_DIR"
}
trap cleanup EXIT

cargo build --locked --release --manifest-path "$ROOT/Cargo.toml" -p falkorgremlin-module
for port in "$GREMLIN_PORT" "$VALKEY_PORT" "$TLS_PORT"; do
  # With host networking, tests would otherwise run against, and modify, whatever is listening.
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "Port $port is already in use" >&2
    exit 1
  fi
done
# Loads only FalkorGremlin and expects it to refuse, which stops the server.
refuses_to_load() {
  local expected=$1 status=0 output
  shift
  output=$(docker run --rm --network none --entrypoint timeout -v "$MODULE:/tmp/libfalkorgremlin_module.so:ro" "$IMAGE" \
    20 redis-server --loadmodule /tmp/libfalkorgremlin_module.so graph social "$@" 2>&1) || status=$?
  if [[ $status != 1 || $output != *"$expected"* ]]; then
    printf 'The module did not refuse to load (status %s), expected "%s":\n%s\n' "$status" "$expected" "$output" >&2
    exit 1
  fi
}
refuses_to_load "load FalkorDB 6.4 or later before FalkorGremlin"
refuses_to_load "require tls-cert-file and tls-key-file" bind 0.0.0.0

docker run --detach --rm --name "$CONTAINER" --network host \
  -e "VALKEY_ARGS=--bind 127.0.0.1 --port $VALKEY_PORT --requirepass secret --enable-module-command local" \
  -e "REDIS_ARGS=--bind 127.0.0.1 --port $VALKEY_PORT --requirepass secret --enable-module-command local" \
  -e "FALKORDB_ARGS=--loadmodule /tmp/libfalkorgremlin_module.so graph social port $GREMLIN_PORT valkey-port $VALKEY_PORT" \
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

redis-cli -p "$VALKEY_PORT" -a secret --no-auth-warning GRAPH.QUERY social \
  "CREATE (:Person:Employee {name:'Alice', active:true, score:1.0000000000000002, samples:[1, 1.0000000000000002], wide:9.223372036854776e18, widened:0.10000000149011612, department:'sales'}), (:Person {name:'Bob', age:37}), (:Person {name:'Carol', department:'sales'})" >/dev/null
redis-cli -p "$VALKEY_PORT" -a secret --no-auth-warning GRAPH.QUERY social \
  "MATCH (a:Person {name:'Alice'}), (b:Person {name:'Bob'}), (c:Person {name:'Carol'}) CREATE (a)-[:KNOWS {channel:'work'}]->(b), (a)-[:KNOWS {channel:'work'}]->(b), (b)-[:KNOWS {channel:'home'}]->(a), (b)-[:KNOWS]->(c), (a)-[:LIKES {weight:0.5, since:2020}]->(c), (c)-[:LIKES]->(c)" >/dev/null
redis-cli -p "$VALKEY_PORT" -a secret --no-auth-warning ACL SETUSER blocked on '>blockedpass' +ping >/dev/null
redis-cli -p "$VALKEY_PORT" -a secret --no-auth-warning ACL SETUSER wronggraph on '>wronggraphpass' '~other' +graph.ro_query >/dev/null
redis-cli -p "$VALKEY_PORT" -a secret --no-auth-warning ACL SETUSER reader on '>readerpass' '~social' +graph.ro_query >/dev/null

python3 -m venv "$TEMP_DIR/python"
"$TEMP_DIR/python/bin/pip" install --quiet -r "$ROOT/tests/integration/requirements.txt"
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/metrics_check.py"

# Runs alongside the other checks, on its own servers.
"$ROOT/tests/integration/cluster.sh" "$MODULE" "$IMAGE" "$TEMP_DIR/python/bin/python" &
CLUSTER_CHECK=$!
# Runs alongside the other checks, because it waits longer than the former fixed 30 second limit.
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/idle_check.py" keeps 32 &
IDLE_CHECK=$!
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/driver_check.py"

FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/request_options_check.py"

FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/multi_graph_check.py" one

mvn -q -f "$ROOT/tests/integration/java/pom.xml" compile dependency:build-classpath \
  -Dmdep.outputFile="$TEMP_DIR/java-classpath"
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
java -cp "$ROOT/tests/integration/java/target/classes:$(cat "$TEMP_DIR/java-classpath")" \
  org.falkordb.gremlin.DriverCheck

# A published port reaches the container from another address, as a remote client would.
mkdir -p "$TLS_DIR"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=Test CA" \
  -addext "keyUsage=critical,keyCertSign" -keyout "$TLS_DIR/ca.key" -out "$TLS_DIR/ca.pem" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout "$TLS_DIR/server.key" -out "$TLS_DIR/server.csr" 2>/dev/null
openssl x509 -req -in "$TLS_DIR/server.csr" -CA "$TLS_DIR/ca.pem" -CAkey "$TLS_DIR/ca.key" -CAcreateserial -days 2 \
  -extfile <(printf 'subjectAltName=DNS:localhost\nauthorityKeyIdentifier=keyid\n') -out "$TLS_DIR/server.pem" 2>/dev/null
keytool -importcert -noprompt -alias test-ca -file "$TLS_DIR/ca.pem" -keystore "$TLS_DIR/trust.jks" -storetype JKS -storepass changeit 2>/dev/null
chmod 644 "$TLS_DIR/server.key"
docker run --detach --rm --name "$CONTAINER-tls" -p "127.0.0.1:$TLS_PORT:8182" -e BROWSER=0 \
  -e "VALKEY_ARGS=--requirepass secret" -e "REDIS_ARGS=--requirepass secret" \
  -e "FALKORDB_ARGS=--loadmodule /tmp/libfalkorgremlin_module.so graph social allow-writes true bind 0.0.0.0 tls-cert-file /tls/server.pem tls-key-file /tls/server.key" \
  -v "$MODULE:/tmp/libfalkorgremlin_module.so:ro" -v "$TLS_DIR:/tls:ro" "$IMAGE" >/dev/null
for _ in $(seq 60); do
  docker logs "$CONTAINER-tls" 2>&1 | grep -q "FalkorGremlin is listening on 0.0.0.0:8182" && break
  sleep 0.25
done
FALKORGREMLIN_TEST_TLS_PORT="$TLS_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/tls_check.py" "$TLS_DIR/ca.pem"
FALKORGREMLIN_TEST_TLS_PORT="$TLS_PORT" \
java -cp "$ROOT/tests/integration/java/target/classes:$(cat "$TEMP_DIR/java-classpath")" \
  org.falkordb.gremlin.TlsCheck "$TLS_DIR/trust.jks"
docker stop "$CONTAINER-tls" >/dev/null

FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/large_response_check.py"

if [[ ${FALKORGREMLIN_BENCHMARK:-0} == 1 ]]; then
  FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
  FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
    "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/latency_check.py"
fi

wait "$CLUSTER_CHECK"
# wire_check.py unloads the module.
wait "$IDLE_CHECK"
FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/wire_check.py"

redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning ACL SETUSER writer on '>writerpass' '~social' +graph.query +graph.ro_query >/dev/null
redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning ACL SETUSER wrongwriter on '>wrongwriterpass' '~other' +graph.query >/dev/null
redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning MODULE LOAD \
  /tmp/libfalkorgremlin_module.so graph social port "$GREMLIN_PORT" valkey-port "$VALKEY_PORT" allow-writes true idle-timeout-s 10 >/dev/null
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  java -cp "$ROOT/tests/integration/java/target/classes:$(cat "$TEMP_DIR/java-classpath")" \
  org.falkordb.gremlin.ApplicationCheck
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/application_check.py"

RESULTSET_SIZE=$(redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning GRAPH.CONFIG GET RESULTSET_SIZE | tail -1)
redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning GRAPH.CONFIG SET RESULTSET_SIZE 2 >/dev/null
FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/write_result_check.py"
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  java -cp "$ROOT/tests/integration/java/target/classes:$(cat "$TEMP_DIR/java-classpath")" \
  org.falkordb.gremlin.WriteResultCheck
redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning GRAPH.CONFIG SET RESULTSET_SIZE "$RESULTSET_SIZE" >/dev/null

FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/idle_check.py" closes 10 &
IDLE_CHECK=$!
FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/write_check.py"
wait "$IDLE_CHECK"
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/login_limit_check.py"

redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning MODULE UNLOAD falkorgremlin >/dev/null
redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning MODULE LOAD \
  /tmp/libfalkorgremlin_module.so port "$GREMLIN_PORT" valkey-port "$VALKEY_PORT" allow-writes true >/dev/null
FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/multi_graph_check.py" any
FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/repeat_count_check.py"

FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" FALKORGREMLIN_TEST_VALKEY_PORT="$VALKEY_PORT" \
  "$TEMP_DIR/python/bin/python" "$ROOT/tests/integration/python/label_check.py"
redis-cli -e -p "$VALKEY_PORT" -a secret --no-auth-warning GRAPH.QUERY g "CREATE (:Tmp)" >/dev/null
FALKORGREMLIN_TEST_GREMLIN_PORT="$GREMLIN_PORT" \
java -cp "$ROOT/tests/integration/java/target/classes:$(cat "$TEMP_DIR/java-classpath")" \
  org.falkordb.gremlin.MultiGraphCheck
