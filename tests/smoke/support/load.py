"""Measure arrivals from their scheduled time while the other app stays busy."""
import math
import threading
import time
from concurrent.futures import ThreadPoolExecutor


def summary(values):
    ordered = sorted(values)

    def percentile(fraction):
        return round(ordered[math.ceil(len(values) * fraction) - 1] * 1000, 3)

    return {"count": len(values), "p50Ms": percentile(.50), "p95Ms": percentile(.95),
            "p99Ms": percentile(.99), "maxMs": percentile(1)}


def sample(read, count, load=None, clients=1, pace=0):
    done = threading.Event()
    started = threading.Barrier(clients + 1)

    def worker(client):
        durations = []
        started.wait(10)
        while not done.is_set():
            begin = time.monotonic()
            load(client, len(durations))
            durations.append(time.monotonic() - begin)
            if pace:
                done.wait(pace)
        return durations

    def request(index, scheduled):
        dispatched = time.monotonic()
        read(index)
        completed = time.monotonic()
        return completed - scheduled, dispatched - scheduled, completed - dispatched

    with ThreadPoolExecutor(max_workers=clients + 8) as pool:
        jobs = [pool.submit(worker, i) for i in range(clients)] if load else []
        try:
            if jobs:
                started.wait(10)
            first = time.monotonic()
            reads = []
            for index in range(count):
                scheduled = first + index * .025
                while (remaining := scheduled - time.monotonic()) > 0:
                    time.sleep(remaining / 2)
                reads.append(pool.submit(request, index, scheduled))
            measurements = [f.result() for f in reads]
        finally:
            done.set()
        durations = [duration for f in jobs for duration in f.result()]
    elapsed, delay, http = zip(*measurements)
    return {**summary(elapsed), "dispatch": summary(delay), "http": summary(http)}, durations, time.monotonic() - first
