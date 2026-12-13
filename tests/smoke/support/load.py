"""Measure arrivals from their scheduled time while the other app stays busy."""
import math
import multiprocessing
import os
import threading
import time
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor

from support import app


def summary(values):
    ordered = sorted(values)

    def percentile(fraction):
        return round(ordered[math.ceil(len(values) * fraction) - 1] * 1000, 3)

    return {"count": len(values), "p50Ms": percentile(.50), "p95Ms": percentile(.95),
            "p99Ms": percentile(.99), "maxMs": percentile(1)}


def _reader(port, host, sessions, count, control):
    cpu = os.environ.get("KONAE_TEST_READER_CPU")
    if cpu is not None:
        os.sched_setaffinity(0, {int(cpu)})
    stages = {}

    def request(index, scheduled):
        dispatched = time.monotonic()
        result = app.call(port, host, "actions_invoke", {"name": "entries.mine", "input": {}},
                          sessions[index % len(sessions)], timing=stages)
        assert result == []
        completed = time.monotonic()
        return completed - scheduled, dispatched - scheduled, completed - dispatched

    with control, ThreadPoolExecutor(max_workers=8) as pool:
        control.send("ready")
        if not control.poll(15) or control.recv() != "start":
            raise RuntimeError("The writer did not start")
        first = time.monotonic()
        reads = []
        for index in range(count):
            scheduled = first + index * .025
            while (remaining := scheduled - time.monotonic()) > 0:
                time.sleep(remaining / 2)
            reads.append(pool.submit(request, index, scheduled))
        elapsed, delay, http = zip(*(f.result() for f in reads))
    return {**summary(elapsed), "dispatch": summary(delay), "http": summary(http),
            "server": {name: summary(values) for name, values in stages.items()}}


def sample(port, host, sessions, count, load=None, clients=1, pace=0):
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

    context = multiprocessing.get_context("spawn")
    parent, child = context.Pipe()
    with parent, child, ProcessPoolExecutor(max_workers=1, mp_context=context) as reader:
        result = reader.submit(_reader, port, host, sessions, count, child)
        if not parent.poll(15) or parent.recv() != "ready":
            raise RuntimeError("The reader did not start")
        with ThreadPoolExecutor(max_workers=clients) as pool:
            jobs = [pool.submit(worker, i) for i in range(clients)] if load else []
            try:
                if jobs:
                    started.wait(10)
                first = time.monotonic()
                parent.send("start")
                measured = result.result()
            finally:
                done.set()
            durations = [duration for f in jobs for duration in f.result()]
            return measured, durations, time.monotonic() - first
