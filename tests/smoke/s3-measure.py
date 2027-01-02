#!/usr/bin/env python3
"""Measure a command's S3 requests through a loopback proxy."""
import json
import subprocess
import sys
import time

from support.rustfs import traffic_meter


def main(command):
    with traffic_meter() as meter:
        started = time.monotonic()
        result = subprocess.run(command)
        seconds = time.monotonic() - started
        print(json.dumps(dict(processExit=result.returncode, seconds=seconds,
                              s3ProxyCounters=meter.totals().get("setup", {}))))
        return result.returncode


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
