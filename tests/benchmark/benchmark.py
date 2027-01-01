"""Measures how Gremlin load affects the latency and memory of the database.

Run tests/benchmark/run.sh, which starts a server of its own for this script. Every client is a
process, so that Python's global lock does not add to the latency of another client.
"""
import json
import math
import multiprocessing
import os
import random
import subprocess
import sys
from collections import defaultdict
from contextlib import closing
from pathlib import Path
from time import perf_counter, sleep

import redis
from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __

GRAPH = "benchmark"
VERTICES = 20_000
EDGES_PER_VERTEX = 5
CITIES = 50
WALK_LENGTH = 3
REPLY_SIZE = 10_000
BATCH_SIZE = 500
PROBE_PAUSE_S = 0.002
# Keeps a broken connection from filling the report with failures.
FAILURE_PAUSE_S = 0.1
SEED = 1
CLIENTS = int(os.environ.get("FALKORGREMLIN_BENCHMARK_CLIENTS", "8"))
IDLE_S = int(os.environ.get("FALKORGREMLIN_BENCHMARK_IDLE_S", "10"))
LOADED_S = int(os.environ.get("FALKORGREMLIN_BENCHMARK_LOADED_S", "30"))
TIMEOUT_MS = int(os.environ["FALKORGREMLIN_BENCHMARK_TIMEOUT_MS"])
CONTAINER = os.environ["FALKORGREMLIN_BENCHMARK_CONTAINER"]


def connect():
    return redis.Redis(port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]), password="secret", socket_timeout=60)


def cypher(client, query, command="GRAPH.QUERY"):
    return client.execute_command(command, GRAPH, query)


def person(g, rng):
    return g.V().has("Person", "uid", rng.randrange(VERTICES))


def indexed_read(g, rng):
    assert len(person(g, rng).values("name").to_list()) == 1


def bounded_walk(g, rng):
    assert person(g, rng).repeat(__.out("KNOWS")).times(WALK_LENGTH).dedup().count().next() > 0


def grouped_count(g, rng):
    assert sum(g.V().has_label("Person").group_count().by("city").next().values()) == VERTICES


def batched_reply(g, rng):
    people = g.with_("batchSize", BATCH_SIZE).V().has_label("Person").limit(REPLY_SIZE)
    assert len(people.element_map().to_list()) == REPLY_SIZE


# Each traversal with its share of the requests.
WORKLOAD = {indexed_read: 60, bounded_walk: 25, grouped_count: 10, batched_reply: 5}


def measure(name, run, *arguments):
    """Returns (name, outcome, seconds). No failure may end the run, because that would lose the report."""
    begin = perf_counter()
    try:
        run(*arguments)
        outcome = "successful"
    except Exception as error:
        # gremlinpython, Redis, and sockets each have a timeout of their own.
        messages = ("timed out", "exceeded its timeout")
        timed_out = isinstance(error, (TimeoutError, redis.TimeoutError)) or any(m in str(error) for m in messages)
        outcome = "timed out" if timed_out else "failed"
        if not timed_out:
            print(f"{name} failed: {error!r}", file=sys.stderr)
            sleep(FAILURE_PAUSE_S)
    return name, outcome, perf_counter() - begin


def gremlin_client(number, ready, start, stop, results):
    """Runs random traversals until `stop`."""
    rng = random.Random(SEED * 1000 + number)
    samples = []
    url = f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin"
    with closing(DriverRemoteConnection(url, GRAPH, username="default", password="secret")) as remote:
        g = traversal().with_remote(remote)
        for run in WORKLOAD:
            measure(run.__name__, run, g, rng)
        ready.release()
        start.wait()
        while not stop.is_set():
            [run] = rng.choices(list(WORKLOAD), WORKLOAD.values())
            samples.append(measure(run.__name__, run, g, rng))
    results.put(samples)


def probe(seconds):
    """Sends RESP and Cypher commands at a steady pace, as another application would."""
    rng = random.Random(SEED)
    samples = []
    with connect() as client:
        end = perf_counter() + seconds
        while perf_counter() < end:
            lookup = f"CYPHER uid={rng.randrange(VERTICES)} MATCH (n:Person {{uid: $uid}}) RETURN n.name"
            for name, run in (
                ("RESP PING", client.ping),
                ("Cypher indexed read", lambda: cypher(client, lookup, "GRAPH.RO_QUERY")),
            ):
                samples.append(measure(name, run))
                sleep(PROBE_PAUSE_S)
    return samples


def create_fixture(client):
    cypher(client, "CREATE INDEX FOR (n:Person) ON (n.uid)")
    cypher(
        client,
        f"UNWIND range(0, {VERTICES - 1}) AS i "
        f"CREATE (:Person {{uid: i, name: 'person ' + i, city: 'city ' + (i % {CITIES})}})",
    )
    rng = random.Random(SEED)
    edges = [(source, rng.randrange(VERTICES)) for source in range(VERTICES) for _ in range(EDGES_PER_VERTEX)]
    for index in range(0, len(edges), 10_000):
        pairs = ",".join(f"[{source},{target}]" for source, target in edges[index:index + 10_000])
        cypher(
            client,
            f"UNWIND [{pairs}] AS e MATCH (a:Person {{uid: e[0]}}), (b:Person {{uid: e[1]}}) CREATE (a)-[:KNOWS]->(b)",
        )
    created = [cypher(client, query)[1][0][0] for query in (
        "MATCH (n:Person) RETURN count(n)", "MATCH ()-[r:KNOWS]->() RETURN count(r)",
    )]
    assert created == [VERTICES, len(edges)], created


class DatabaseMemory:
    """The resident memory of the database process, as Linux counts it."""

    def __init__(self, client):
        self.process = client.info("server")["process_id"]

    def run(self, command):
        return subprocess.run(
            ["docker", "exec", "--user", "root", CONTAINER, "sh", "-c", command],
            check=True, capture_output=True, text=True,
        ).stdout

    def reset_peak(self):
        self.run(f"echo 5 > /proc/{self.process}/clear_refs")

    def read(self):
        """The current and the highest size in MiB."""
        status = dict(line.split(":", 1) for line in self.run(f"cat /proc/{self.process}/status").splitlines())
        return [int(status[key].split()[0]) / 1024 for key in ("VmRSS", "VmHWM")]


def percentile(samples, share):
    return sorted(samples)[math.ceil(len(samples) * share) - 1] * 1000


def summarize(samples):
    """Latency covers successful requests only. Others are counted, because a timeout is not a latency."""
    by_name = defaultdict(lambda: defaultdict(list))
    for name, outcome, seconds in samples:
        by_name[name][outcome].append(seconds)
    summary = {}
    for name, outcomes in by_name.items():
        successful = outcomes["successful"]
        summary[name] = {
            "successful": len(successful),
            "timed out": len(outcomes["timed out"]),
            "failed": len(outcomes["failed"]),
            "p95 ms": round(percentile(successful, 0.95), 3) if successful else None,
            "p99 ms": round(percentile(successful, 0.99), 3) if successful else None,
        }
    return summary


def table(title, summary):
    print(f"\n{title}\n\n| Request | Successful | Timed out | Failed | p95 | p99 |\n| --- | ---: | ---: | ---: | ---: | ---: |")
    for name, row in summary.items():
        latency = " | ".join("–" if row[key] is None else f"{row[key]:.2f} ms" for key in ("p95 ms", "p99 ms"))
        print(f"| {name} | {row['successful']:,} | {row['timed out']:,} | {row['failed']:,} | {latency} |")


def main():
    with connect() as client:
        create_fixture(client)
        memory = DatabaseMemory(client)

    ready, start, stop = multiprocessing.Semaphore(0), multiprocessing.Event(), multiprocessing.Event()
    results = multiprocessing.Queue()
    clients = [
        multiprocessing.Process(target=gremlin_client, args=(number, ready, start, stop, results), daemon=True)
        for number in range(CLIENTS)
    ]
    for process in clients:
        process.start()
    for _ in clients:
        assert ready.acquire(timeout=60), "a Gremlin client did not become ready"

    # The clients are connected and have warmed up, but are quiet.
    idle = probe(IDLE_S)
    memory.reset_peak()
    before, _ = memory.read()
    start.set()
    loaded = probe(LOADED_S)
    stop.set()
    gremlin = [sample for _ in clients for sample in results.get(timeout=60)]
    for process in clients:
        process.join(10)
    _, peak = memory.read()

    report = {
        "settings": {
            "image": os.environ["FALKORGREMLIN_BENCHMARK_IMAGE"], "cpus": os.cpu_count(),
            "vertices": VERTICES, "edges": VERTICES * EDGES_PER_VERTEX, "clients": CLIENTS,
            "idle seconds": IDLE_S, "loaded seconds": LOADED_S, "query timeout ms": TIMEOUT_MS,
            "reply size": REPLY_SIZE, "batch size": BATCH_SIZE, "walk length": WALK_LENGTH,
            "workload %": {run.__name__: share for run, share in WORKLOAD.items()},
        },
        "idle": summarize(idle), "loaded": summarize(loaded), "gremlin": summarize(gremlin),
        "memory MiB": {"before load": round(before), "peak under load": round(peak)},
    }
    for name, value in report["settings"].items():
        print(f"- {name}: {value}")
    table("Other traffic without Gremlin load", report["idle"])
    table("Other traffic under Gremlin load", report["loaded"])
    table("Gremlin load", report["gremlin"])
    print(f"\nDatabase memory (RSS): {before:.0f} MiB before the load, {peak:.0f} MiB at its peak")
    if output := os.environ.get("FALKORGREMLIN_BENCHMARK_OUTPUT"):
        Path(output).write_text(json.dumps(report, indent=2) + "\n")
    assert set(report["gremlin"]) == {run.__name__ for run in WORKLOAD}, "a traversal never ran"
    failed = sum(row["failed"] for phase in ("idle", "loaded", "gremlin") for row in report[phase].values())
    assert failed == 0, f"{failed} requests failed"


if __name__ == "__main__":
    main()
