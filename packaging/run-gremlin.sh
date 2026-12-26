#!/bin/sh
# Starts FalkorDB with FalkorGremlin loaded after it.
#   GREMLIN_GRAPH  the graph to serve, "g" by default
#   GREMLIN_ARGS   more module options, such as "allow-writes true"
set -eu
export FALKORDB_ARGS="${FALKORDB_ARGS:-} --loadmodule /usr/local/lib/libfalkorgremlin_module.so graph ${GREMLIN_GRAPH:-g} ${GREMLIN_ARGS:-}"
exec "${FALKORDB_BIN_PATH}/run.sh"
