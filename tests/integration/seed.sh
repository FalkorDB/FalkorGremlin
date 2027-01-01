#!/usr/bin/env bash
# Creates the graph "social" that the application checks read. Usage: seed.sh VALKEY_PORT
set -euo pipefail

redis-cli -e -p "$1" -a secret --no-auth-warning GRAPH.QUERY social \
  "CREATE (:Person:Employee {name:'Alice', active:true, score:1.0000000000000002, samples:[1, 1.0000000000000002], wide:9.223372036854776e18, widened:0.10000000149011612, department:'sales'}), (:Person {name:'Bob', age:37}), (:Person {name:'Carol', department:'sales'})" >/dev/null
redis-cli -e -p "$1" -a secret --no-auth-warning GRAPH.QUERY social \
  "MATCH (a:Person {name:'Alice'}), (b:Person {name:'Bob'}), (c:Person {name:'Carol'}) CREATE (a)-[:KNOWS {channel:'work'}]->(b), (a)-[:KNOWS {channel:'work'}]->(b), (b)-[:KNOWS {channel:'home'}]->(a), (b)-[:KNOWS]->(c), (a)-[:LIKES {weight:0.5, since:2020}]->(c), (c)-[:LIKES]->(c)" >/dev/null
