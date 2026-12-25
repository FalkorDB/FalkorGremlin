#!/usr/bin/env bash
# Starts an image as the README describes and runs the README's Python example against it.
# Usage: packaging/test-image.sh IMAGE. Needs Docker with host networking and gremlinpython.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
IMAGE=$1
CONTAINER="falkorgremlin-image-$$"
trap 'docker stop "$CONTAINER" >/dev/null 2>&1 || true' EXIT

for port in 6379 8182; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "Port $port is already in use" >&2
    exit 1
  fi
done
docker run --detach --rm --name "$CONTAINER" --network host -e BROWSER=0 \
  -e VALKEY_ARGS="--bind 127.0.0.1 --requirepass secret" -e GREMLIN_GRAPH=social "$IMAGE" >/dev/null
for _ in $(seq 120); do
  docker logs "$CONTAINER" 2>&1 | grep -q "FalkorGremlin is listening on 127.0.0.1:8182" && break
  sleep 0.25
done
docker exec "$CONTAINER" redis-cli -a secret --no-auth-warning GRAPH.QUERY social \
  "CREATE (:Person {name: 'Alice'})-[:KNOWS]->(:Person {name: 'Bob'})" >/dev/null

output=$(python3 - "$ROOT/README.md" <<'PY'
import re
import sys

example = re.search(r"```python\n(.*?)```", open(sys.argv[1]).read(), re.S).group(1)
exec(compile(example, "README.md", "exec"))
PY
)
echo "$output"
[[ $output == $'2\n[\'Bob\']' ]] || { docker logs "$CONTAINER" >&2; echo "Unexpected output" >&2; exit 1; }
