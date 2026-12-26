#!/usr/bin/env bash
# Checks a cluster of three nodes with different addresses. run.sh starts this next to its own checks.
# Usage: cluster.sh MODULE IMAGE PYTHON
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
MODULE=$1 IMAGE=$2 PYTHON=$3
FIRST_PORT=${FALKORGREMLIN_TEST_CLUSTER_PORT:-18190}
NAME="falkorgremlin-cluster-$$"
# Under the repository, because Docker must be able to mount it.
TLS_DIR="$ROOT/target/cluster-tls-$$"

cleanup() {
  docker stop "$NAME-1" "$NAME-2" "$NAME-3" >/dev/null 2>&1 || true
  docker network rm "$NAME" >/dev/null 2>&1 || true
  rm -rf "$TLS_DIR"
}
trap cleanup EXIT

mkdir -p "$TLS_DIR"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=Test CA" \
  -addext "keyUsage=critical,keyCertSign" -keyout "$TLS_DIR/ca.key" -out "$TLS_DIR/ca.pem" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=node" -keyout "$TLS_DIR/node.key" -out "$TLS_DIR/node.csr" 2>/dev/null
openssl x509 -req -in "$TLS_DIR/node.csr" -CA "$TLS_DIR/ca.pem" -CAkey "$TLS_DIR/ca.key" -CAcreateserial -days 2 \
  -extfile <(printf 'subjectAltName=DNS:localhost,IP:127.0.0.1,DNS:node1,DNS:node2,DNS:node3\nauthorityKeyIdentifier=keyid\n') \
  -out "$TLS_DIR/node.pem" 2>/dev/null
chmod 644 "$TLS_DIR/node.key"

docker network create "$NAME" >/dev/null
start() {
  local node=$1 options=$2
  local valkey="--requirepass secret --masterauth secret --cluster-enabled yes --cluster-announce-hostname node$node \
    --cluster-preferred-endpoint-type hostname --tls-port 6380 --tls-cluster yes \
    --tls-cert-file /tls/node.pem --tls-key-file /tls/node.key --tls-ca-cert-file /tls/ca.pem"
  docker run --detach --rm --name "$NAME-$node" --network "$NAME" --network-alias "node$node" \
    -p "127.0.0.1:$((FIRST_PORT + node)):8182" -e BROWSER=0 -e "VALKEY_ARGS=$valkey" -e "REDIS_ARGS=$valkey" \
    -e "FALKORDB_ARGS=--loadmodule /tmp/libfalkorgremlin_module.so allow-writes true bind 0.0.0.0 tls-cert-file /tls/node.pem tls-key-file /tls/node.key $options" \
    -v "$MODULE:/tmp/libfalkorgremlin_module.so:ro" -v "$TLS_DIR:/tls:ro" "$IMAGE" >/dev/null
}
start 1 "valkey-port 6380 valkey-tls-ca-file /tls/ca.pem valkey-tls-cert-file /tls/node.pem valkey-tls-key-file /tls/node.key"
start 2 "cluster-plaintext true"
start 3 ""

cli() {
  local node=$1
  shift
  docker exec "$NAME-$node" redis-cli -e -a secret --no-auth-warning "$@"
}
for node in 1 2 3; do
  for _ in $(seq 120); do
    docker logs "$NAME-$node" 2>&1 | grep -q "FalkorGremlin is listening on 0.0.0.0:8182" && break
    sleep 0.25
  done
  # Every node checks passwords and permissions itself.
  cli "$node" ACL SETUSER reader on '>readerpass' '~social' '~fraud' +graph.ro_query >/dev/null
done
# Other checks slow the nodes down, so wait for each step instead of using redis-cli --cluster.
for node in 2 3; do
  address=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$NAME-$node")
  cli 1 CLUSTER MEET "$address" 6380 >/dev/null
done
cli 1 CLUSTER ADDSLOTSRANGE 0 5460 >/dev/null
cli 2 CLUSTER ADDSLOTSRANGE 5461 10922 >/dev/null
cli 3 CLUSTER ADDSLOTSRANGE 10923 16383 >/dev/null
for node in 1 2 3; do
  for _ in $(seq 120); do
    cli "$node" CLUSTER INFO | grep -q "cluster_state:ok" && [[ $(cli "$node" CLUSTER SLOTS | grep -c '^node') == 3 ]] && break
    sleep 0.25
  done
done

"$PYTHON" "$ROOT/tests/integration/python/cluster_check.py" "$TLS_DIR/ca.pem" "$FIRST_PORT" "$NAME"
