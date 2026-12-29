"""Exercise durable route and Call recovery through the Kernel on loopback RustFS.

Run with tests/smoke/with-rustfs.py and pass the Konae binary. Optionally pass
--bootstrap-binary to start with a build that predates the route catalog.
"""
import argparse
import json
import os
import sqlite3
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from support import app as smoke
from support import installation
from support.s3 import S3Gate

app = smoke.APP_ID
owner_host = 'app.localhost'
call = smoke.call


def rpc(port, name, arguments, owner):
    return call(port, owner_host, name, dict(projectId=app, **arguments), owner, owner=True)


def assert_route(port, route, expected):
    try:
        with urlopen(Request(f'http://127.0.0.1:{port}/p/{route}/', headers={'Host': 'localhost'}), timeout=10) as response:
            assert response.status == expected, (route, response.status, expected)
            assert smoke.RELEASE_MARKER in response.read().decode()
    except HTTPError as error:
        assert error.code == expected, (route, error.code, expected)


def query(db, sql):
    try:
        with sqlite3.connect(db.as_uri() + '?mode=ro', uri=True) as connection:
            return connection.execute(sql).fetchall()
    except sqlite3.OperationalError as error:
        if "no such table" in str(error):
            return []
        raise


def crash(gate, proc, pool, at, invoke, *, committed=lambda: True):
    gate.arm(lambda path: path.split('?')[0].endswith(f'/apps/{app}/data/head')
             and not gate.reached.is_set() and committed(), at)
    request = pool.submit(invoke)
    if not gate.reached.wait(12):
        if request.done():
            raise AssertionError(f'request finished without reaching the gate: {request.result()}')
        raise AssertionError('the app head PUT was not observed')
    proc.kill()
    proc.wait(timeout=5)
    gate.abort()
    try:
        request.result(timeout=10)
    except OSError:
        pass
    finally:
        gate.open()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--bootstrap-binary", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    seed_binary = args.bootstrap_binary.resolve() if args.bootstrap_binary else binary
    with (
        tempfile.TemporaryDirectory(prefix="konae-catalog-crash-") as temp,
        ThreadPoolExecutor(1) as pool,
        S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate,
    ):
        live = Path(temp) / "live"
        env = dict(os.environ, **installation.setting(live))
        env.update(KONAE_DOMAIN='localhost', KONAE_PUBLIC_ORIGIN=f'http://{owner_host}',
                   KONAE_STORAGE_SECRET='isolated catalog recovery fixture key', KONAE_SETUP_KEY=smoke.SETUP_KEY,
                   KONAE_STORAGE_S3_ENDPOINT=gate.endpoint,
                   KONAE_STORAGE_LEASE_SECONDS='15', TOKIO_WORKER_THREADS='4', RUST_MIN_STACK='16777216')
        for key in ('BUCKET', 'ACCESS_KEY', 'SECRET_KEY'):
            env['KONAE_STORAGE_S3_' + key] = os.environ['KONAE_TEST_S3_' + key]
        with installation.server(seed_binary, dict(env, KONAE_STORAGE_BOOTSTRAP='1')) as (port, proc):
            _, headers = installation.request(port, '/_konae/owner/signup', {
                'email': smoke.OWNER_EMAIL, 'password': smoke.OWNER_PASSWORD, 'setupKey': smoke.SETUP_KEY,
            }, {'Host': owner_host})
            owner = headers['Set-Cookie'].split(';')[0]
            payload = smoke.published_build(False)
            actions = json.loads(payload['project']['files']['actions.json'])
            actions['actions']['hook.send'] = dict(kind='call', access='anonymous', method='POST',
                                                   url='http://missing.localhost/hooks/test', bindings=[])
            payload['project']['files']['actions.json'] = json.dumps(actions)
            payload['initialModules'] = {name: {'on': True} for name in ('actions', 'calls')}
            rpc(port, 'project_create', {'name': 'Recovery drill', 'slug': 'recovery-drill'}, owner)
            transfer = smoke.upload(port, owner_host, owner, json.dumps(payload).encode(), app)
            observed = rpc(port, 'project_inspect', {}, owner)
            plan = call(port, owner_host, 'release_plan', dict(transferId=transfer, observedSourcesRevision=observed['sourcesRevision']), owner, owner=True)
            receipt = call(port, owner_host, 'release_apply', dict(planId=plan['planId']), owner, owner=True)
            host = receipt['hostname']
            rpc(port, 'path_set', dict(enabled=True, acceptSharedOrigin=True, name='old-route'), owner)
            assert_route(port, 'old-route', 200)
        with installation.server(binary, env) as (port, proc):
            installation.wait(lambda: query(live/'konae.sqlite', "SELECT 1 FROM installation_app_wake_migrations WHERE resource='calls'"), 'Calls migration missing')
            assert_route(port, 'old-route', 200)
            print(json.dumps(dict(upgrade=seed_binary != binary, migratedExistingRoute=True)), flush=True)
        for at, previous, expected in [('before', 'old-route', 'old-route'), ('after', 'old-route', 'new-route')]:
            with installation.server(binary, env) as (port, proc):
                assert_route(port, previous, 200)
                rpc(port, 'path_set', dict(enabled=True, acceptSharedOrigin=True, name=previous), owner)
                crash(gate, proc, pool, at, lambda: rpc(port, 'path_set', dict(enabled=True, acceptSharedOrigin=True, name='new-route'), owner))
            with installation.server(binary, env) as (port, proc):
                assert_route(port, expected, 200)
                assert_route(port, 'old-route' if expected == 'new-route' else 'new-route', 404)
                print(json.dumps(dict(crash=at, route=expected)), flush=True)
        db = live / 'apps' / app / 'data' / 'database.sqlite'
        catalog = live / 'konae.sqlite'
        def inspect():
            return query(db, "SELECT state, attempts, error FROM __konae_calls ORDER BY created_at,id")

        def deadline():
            return query(catalog, "SELECT next_wake_ms FROM installation_app_wakes WHERE resource='calls'")

        def invoke(port):
            return call(port, host, "actions_invoke", {"name": "hook.send", "input": {}})

        terminal = ('failed', 1, 'app-not-found')
        with installation.server(binary, env) as (port, proc):
            invoke(port)
            installation.wait(lambda: inspect() == [terminal] and not deadline(), 'the first Call did not finish')
            crash(gate, proc, pool, 'before', lambda: invoke(port), committed=lambda: len(inspect()) == 2)
        with installation.server(binary, env) as (port, proc):
            installation.wait(lambda: not deadline(), 'the abandoned deadline was not retired')
            assert inspect() == [terminal], inspect()
            print(json.dumps(dict(crash='before app commit', abandonedWakeRetired=True)), flush=True)
            crash(gate, proc, pool, 'after', lambda: invoke(port), committed=lambda: len(inspect()) == 2)
        with installation.server(binary, env) as (port, proc):
            installation.wait(lambda: inspect() == [terminal, terminal] and not deadline(),
                        'the second Call did not finish or its wake was not retired')
            print(json.dumps(dict(crash='after app commit', secondCall=terminal, appVisits=0, wakeRetired=True)), flush=True)


if __name__ == "__main__":
    main()
