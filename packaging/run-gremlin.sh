#!/bin/sh
# Starts FalkorDB with FalkorGremlin loaded after it.
#   GREMLIN_GRAPH  the only graph to serve; without it, clients choose the graph
#   GREMLIN_ARGS   more module options, such as "allow-writes true"
set -eu
export FALKORDB_ARGS="${FALKORDB_ARGS:-} --loadmodule /usr/local/lib/libfalkorgremlin_module.so ${GREMLIN_GRAPH:+graph $GREMLIN_GRAPH} ${GREMLIN_ARGS:-}"
exec "${FALKORDB_BIN_PATH}/run.sh"
