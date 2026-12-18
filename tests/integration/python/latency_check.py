import math
import os
from concurrent.futures import ThreadPoolExecutor
from threading import Event
from time import perf_counter, sleep

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from redis import Redis

BENCH_VERTICES = 37


def p95(samples):
    return sorted(samples)[math.ceil(len(samples) * 0.95) - 1] * 1000


def sample(client):
    timings = {"PING": [], "GRAPH.RO_QUERY": []}
    for _ in range(500):
        start = perf_counter()
        assert client.ping()
        timings["PING"].append(perf_counter() - start)
        start = perf_counter()
        rows = client.execute_command(
            "GRAPH.RO_QUERY", "social", "MATCH (n:Person) RETURN count(n)"
        )
        assert rows[1] == [[3]], rows
        timings["GRAPH.RO_QUERY"].append(perf_counter() - start)
        sleep(0.002)
    return {name: p95(values) for name, values in timings.items()}


def gremlin_load(stop, running):
    remote = DriverRemoteConnection(
        f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin",
        "g",
        username="default",
        password="secret",
    )
    try:
        g = traversal().withRemote(remote)
        durations = []
        while not stop.is_set():
            start = perf_counter()
            count = g.V().hasLabel("Bench").out("LOAD").out("LOAD").out("LOAD").count().next()
            assert count == BENCH_VERTICES**4, count
            durations.append(perf_counter() - start)
            running.set()
        return durations
    finally:
        remote.close()


def main():
    with Redis(
        host="127.0.0.1",
        port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]),
        password="secret",
        socket_timeout=5,
    ) as client:
        client.execute_command(
            "GRAPH.QUERY",
            "social",
            f"UNWIND range(1,{BENCH_VERTICES}) AS i CREATE (:Bench {{i:i}})",
        )
        client.execute_command(
            "GRAPH.QUERY", "social", "MATCH (a:Bench), (b:Bench) CREATE (a)-[:LOAD]->(b)"
        )
        baseline = sample(client)
        stop, running = Event(), Event()
        with ThreadPoolExecutor(max_workers=1) as executor:
            worker = executor.submit(gremlin_load, stop, running)
            try:
                if not running.wait(10):
                    if worker.done():
                        worker.result()
                    raise TimeoutError("Gremlin load did not complete its warm-up traversal")
                loaded = sample(client)
            finally:
                stop.set()
            durations = worker.result()
        assert len(durations) > 1, "No concurrent traversal completed"
        for name in baseline:
            print(f"{name} p95: {baseline[name]:.3f} ms baseline, {loaded[name]:.3f} ms under load")
        print(f"Gremlin load: {len(durations)} traversals including warm-up, p95 {p95(durations):.3f} ms")


if __name__ == "__main__":
    main()
