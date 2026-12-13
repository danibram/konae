import subprocess

from support import installation
from support.installation import server

FIRST_KEY = "first-synthetic-key-for-the-year-campaign"


class Divergence(AssertionError):
    pass


def equal(actual, expected, check):
    if actual != expected:
        raise Divergence(check)


def cli(binary, env, *args):
    result = subprocess.run([binary, *args], env=env, capture_output=True, timeout=90)
    if result.returncode:
        raise AssertionError(result.stderr.decode(errors="replace")[-1500:])
    return result.stdout


def capture(binary, env, previous, kinds):
    def finished():
        reports = installation.targets(port)
        observed = {r["kind"] for r in reports}
        if observed != kinds:
            raise Divergence(f"Missing destinations {sorted(kinds - observed)}; unexpected {sorted(observed - kinds)}")
        for r in reports:
            if r["lastError"] and not r["inProgress"]:
                raise AssertionError(r["lastError"])
        ids = {r["lastCopyId"] for r in reports}
        if not any(r["inProgress"] for r in reports) and len(ids) == 1 and not ids & {None, previous}:
            return ids.pop()
    with server(binary, env) as (port, _):
        return installation.wait(finished, "no new complete point", 120)
