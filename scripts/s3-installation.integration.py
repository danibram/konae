#!/usr/bin/env python3
"""Exercise installation migration and S3 recovery using synthetic HTTP writes.

Run under tests/smoke/with-minio.py for S3 cases. --legacy-binary must be a
pre-consolidation Konae executable. No command builds or modifies real state.
The JSON report lists failures and unexecuted cases separately.
"""
import argparse
import base64
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import traceback
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests/smoke"))
from support import app as smoke
from support import installation
from support.s3 import S3Gate

LEGACY = ('owners.sqlite', 'mcp.sqlite', 'mail.sqlite', 'transfers.sqlite', 'mcp-app-oauth.sqlite')
EMAIL, PASSWORD = smoke.OWNER_EMAIL, smoke.OWNER_PASSWORD
PROJECT = 'installation_draft'
CONVERSATION = 'installation_conversation'
CONTENT = 'Confirmed draft, á ñ 漢字, never published.'


def require(value, message):
    if not value:
        raise AssertionError(message)


class ServerExited(AssertionError):
    pass


@contextmanager
def server(binary, env):
    port = smoke.reserve_port()
    root = Path(env['KONAE_DATA_DIR'])
    log_path = root.parent / (root.name + '-server.log')
    with log_path.open('ab') as log:
        log_start = log.tell()
        proc = subprocess.Popen([str(binary)], env=dict(env, KONAE_KERNEL_PORT=str(port)),
                                stdout=log, stderr=log)
        def ready():
            if proc.poll() is not None:
                with log_path.open('rb') as current_log:
                    current_log.seek(log_start)
                    raise ServerExited(current_log.read().decode(errors='replace')[-6000:])
            try:
                with urlopen(f'http://127.0.0.1:{port}/_konae/health', timeout=.5) as response:
                    return response.status == 200
            except OSError:
                return False
        try:
            installation.wait(ready, 'Server did not start', 30)
            yield port, proc
        except Exception as error:
            error.add_note(log_path.read_text(errors='replace')[-6000:])
            raise
        finally:
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


def env_for(root):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(('KONAE_', 'AWS_', 'MC_', 'MINIO_'))}
    env.update(installation.setting(root), KONAE_SETUP_KEY=smoke.SETUP_KEY,
               TOKIO_WORKER_THREADS='2', AWS_EC2_METADATA_DISABLED='true')
    return env


def rpc(port, cookie, name, args):
    return smoke.call(port, 'localhost', name, args, cookie, owner=True)


def login(port):
    _, headers = installation.request(port, '/_konae/owner/login',
                                {'email': EMAIL, 'password': PASSWORD})
    cookie = headers['Set-Cookie'].split(';')[0]
    permissions = rpc(port, cookie, 'session_inspect', {})['can']
    require(permissions.get('read') and permissions.get('write'), 'Owner cannot read/write')
    return cookie


def conversation_request(port, cookie, suffix='', body=None):
    return installation.request(port, f'/_konae/projects/{PROJECT}/conversations{suffix}', body,
                          {'Host': 'localhost', 'Origin': 'http://localhost', 'Cookie': cookie})[0]


def read_sources(port, cookie, project=PROJECT):
    result = rpc(port, cookie, 'project_sources_read', {'projectId': project})
    transfer = result['transfer']
    require(transfer, 'Saved sources have no download')
    payload = bytearray()
    while True:
        part = rpc(port, cookie, 'transfer_read', {'transferId': transfer['transferId'], 'offset': len(payload)})
        payload.extend(base64.b64decode(part['data']))
        if len(payload) == part['size']:
            break
        require(part['nextOffset'] == len(payload) and part['data'], 'Download made no progress')
    require(hashlib.sha256(payload).hexdigest() == part['sha256'], 'Source download hash mismatch')
    rpc(port, cookie, 'transfer_cancel', {'transferId': transfer['transferId']})
    return json.loads(payload), result['revision']


def save_sources(port, cookie, text=CONTENT, project=PROJECT):
    before = rpc(port, cookie, 'project_inspect', {'projectId': project})
    source = {'id': project, 'name': 'Installation draft', 'slug': 'installation-draft',
              'files': {'index.html': '<main>' + text + '</main>'}, 'directories': [],
              'manifest': {'version': 1, 'visibility': 'private'}, 'updatedAt': 1700000000000}
    transfer = smoke.upload(port, 'localhost', cookie, json.dumps(source).encode(), project)
    rpc(port, cookie, 'project_sources_save', {'projectId': project, 'transferId': transfer,
                                             'expectedRevision': before['sourcesRevision']})
    observed, revision = read_sources(port, cookie, project)
    require(observed['files'] == source['files'], 'Source read-back differs')
    require(revision > before['sourcesRevision'], 'Source revision did not advance')
    return source, revision


def seed(port):
    cookie = smoke.owner_cookie(port)
    require(rpc(port, cookie, 'session_inspect', {})['can']['write'], 'Owner cannot write')
    rpc(port, cookie, 'project_create', {'projectId': PROJECT, 'name': 'Installation draft', 'slug': 'installation-draft'})
    require(rpc(port, cookie, 'project_inspect', {'projectId': PROJECT})['deployment'] is None, 'Draft published')
    source, revision = save_sources(port, cookie)
    credential = rpc(port, cookie, 'token_create', {'scopes': ['read'], 'projectIds': [PROJECT], 'ttlSeconds': 3600})
    listed = rpc(port, cookie, 'tokens_list', {})
    require(credential['tokenId'] in json.dumps(listed), 'Delegated credential read-back failed')
    conversation_request(port, cookie, body={'id': CONVERSATION, 'formatVersion': 1,
                         'piVersion': '1.5.2', 'registryVersion': '1', 'title': CONTENT})
    require(conversation_request(port, cookie, '/' + CONVERSATION)['title'] == CONTENT, 'Conversation read-back')
    claim = conversation_request(port, cookie, '/' + CONVERSATION + '/claim',
                                {'expectedGeneration': 0, 'executorId': 'synthetic-executor', 'continueExplicitly': True})
    conversation_request(port, cookie, '/' + CONVERSATION + '/commit',
                         {'requestId': 'synthetic-write-1', 'expectedSeq': 1, 'generation': claim['generation'],
                          'writes': [[{'type': 'entry', 'value': {'id': 7, 'kind': 'pi.user',
                            'model': [{'role': 'user', 'content': CONTENT, 'timestamp': 1000}]}}]]})
    records = conversation_request(port, cookie, '/' + CONVERSATION + '/records')
    require(CONTENT in json.dumps(records, ensure_ascii=False), 'Conversation record read-back')
    installation.request(port, '/_konae/owner/recover', {'email': EMAIL},
                   {'Host': 'localhost', 'Origin': 'http://localhost', 'Cookie': cookie})
    return {'source': source, 'revision': revision, 'token_id': credential['tokenId']}


def verify(port, model):
    cookie = login(port)
    project = rpc(port, cookie, 'project_inspect', {'projectId': PROJECT})
    require(project['deployment'] is None, 'Recovery activated an unpublished draft')
    source, revision = read_sources(port, cookie)
    require(source['files'] == model['source']['files'], 'Recovery lost saved sources')
    require(revision == model['revision'], 'Recovery changed source revision')
    envelope = conversation_request(port, cookie, '/' + CONVERSATION)
    require(envelope['title'] == CONTENT and envelope['lastSeq'] == 1, 'Recovery lost conversation')
    records = conversation_request(port, cookie, '/' + CONVERSATION + '/records')
    require(CONTENT in json.dumps(records, ensure_ascii=False), 'Recovery lost conversation records')
    if model.get('token_id'):
        require(model['token_id'] in json.dumps(rpc(port, cookie, 'tokens_list', {})), 'Recovery lost delegated credential')
    return cookie


def quote(name):
    return '"' + name.replace('"', '""') + '"'


def snapshot(path):
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
        require(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)], f'{path.name} integrity')
        require(not db.execute('PRAGMA foreign_key_check').fetchall(), f'{path.name} foreign keys')
        schema = {name: (kind, table, sql) for kind, name, table, sql in db.execute(
            "SELECT type,name,tbl_name,sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'")}
        rows = {name: (tuple(r[1] for r in db.execute('PRAGMA table_info(' + quote(name) + ')')),
                        Counter(db.execute('SELECT * FROM ' + quote(name)).fetchall()))
                for name, (kind, _, _) in schema.items() if kind == 'table'}
        return {'schema': schema, 'rows': rows}


def compare_migration(before, destination):
    after = snapshot(destination)
    for filename, original in before.items():
        for name, (kind, table, sql) in original['schema'].items():
            require(name in after['schema'], f'Missing {filename} {kind} {name}')
            observed = after['schema'][name]
            require(observed[:2] == (kind, table), f'Schema collision at {filename}/{name}')
            if kind in ('index', 'trigger', 'view'):
                normalize = lambda s: ' '.join((s or '').split()).replace('IF NOT EXISTS ', '')
                require(normalize(observed[2]) == normalize(sql), f'Changed {kind} {name}')
        for name, (columns, rows) in original['rows'].items():
            observed_columns, observed_rows = after['rows'][name]
            require(columns == observed_columns, f'Changed columns in {filename}/{name}')
            require(not (rows - observed_rows), f'Missing or changed rows in {filename}/{name}')


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Report:
    def __init__(self, path):
        self.path, self.results, self.binaries = path, [], {}
        self.execution = {'argv': sys.argv, 'scriptSha256': digest(Path(__file__)),
                          'rustMinStack': os.environ.get('RUST_MIN_STACK')}

    def record(self, name, status, detail='', elapsed=0):
        self.results.append(dict(case=name, status=status, detail=detail, seconds=round(elapsed, 3)))
        print(json.dumps(self.results[-1]), flush=True)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        pending = self.path.with_suffix('.pending.json')
        pending.write_text(json.dumps({'execution': self.execution, 'binaries': self.binaries,
                                      'cases': self.results}, indent=2) + '\n')
        pending.replace(self.path)

    def run(self, name, function):
        started = time.monotonic()
        try:
            value = function()
        except Exception as error:
            self.record(name, 'failed', ''.join(traceback.format_exception(error))[-16000:], time.monotonic() - started)
            return False, None
        self.record(name, 'passed', elapsed=time.monotonic() - started)
        return True, value


def legacy_fixture(binary, root):
    root.mkdir()
    with server(str(binary), env_for(root)) as (port, _):
        model = seed(port)
    require((root / 'owners.sqlite').exists(), '--legacy-binary already uses consolidated storage')
    with closing(sqlite3.connect(root / 'mcp.sqlite')) as db:
        db.executescript("""CREATE TABLE fixture_events(id INTEGER PRIMARY KEY, body TEXT NOT NULL);
            CREATE INDEX fixture_partial ON fixture_events(body) WHERE id>0;
            CREATE TRIGGER fixture_guard BEFORE INSERT ON fixture_events WHEN NEW.body='forbidden'
            BEGIN SELECT RAISE(ABORT, 'fixture guard'); END;
            INSERT INTO fixture_events VALUES(1, 'kept');""")
    with closing(sqlite3.connect(root / 'mcp-app-oauth.sqlite')) as db:
        db.executescript("""CREATE TABLE app_oauth_codes (
            code_hash TEXT PRIMARY KEY, app_id TEXT NOT NULL, client_id TEXT NOT NULL,
            user_id TEXT NOT NULL, redirect_uri TEXT NOT NULL, challenge TEXT NOT NULL,
            resource TEXT NOT NULL, scope TEXT NOT NULL, expires_at INTEGER NOT NULL, consumed_at INTEGER);
            CREATE TABLE app_oauth_tokens (
            token_hash TEXT PRIMARY KEY, app_id TEXT NOT NULL, client_id TEXT NOT NULL,
            user_id TEXT NOT NULL, resource TEXT NOT NULL, scope TEXT NOT NULL,
            expires_at INTEGER NOT NULL, revoked_at INTEGER);
            CREATE INDEX app_oauth_tokens_actor ON app_oauth_tokens(app_id,user_id,client_id);
            INSERT INTO app_oauth_tokens VALUES('synthetic-hash','fixture-app','fixture-client',
              'fixture-user','http://fixture.localhost','read',4102444800,NULL);""")
    return model


def collision(binary, fixture, root, kind):
    shutil.copytree(fixture, root)
    with closing(sqlite3.connect(root / 'mcp.sqlite')) as db:
        if kind == 'index':
            db.execute('CREATE INDEX app_sessions_expiry ON fixture_events(body)')
        else:
            db.execute('PRAGMA user_version=999')
        db.commit()
    hashes = {name: digest(root / name) for name in LEGACY if (root / name).exists()}
    result = subprocess.run([str(binary)], env=env_for(root), capture_output=True, timeout=15)
    require(result.returncode != 0, 'Invalid legacy schema was accepted')
    require(not (root / 'konae.sqlite').exists(), 'Failed migration activated a partial database')
    require(all(digest(root / name) == hash_ for name, hash_ in hashes.items()), 'Refused migration changed originals')
    require(('collid' if kind == 'index' else 'version') in result.stderr.decode().lower(),
            'Startup failed for an unrelated reason')


def migrate(binary, fixture, model, root):
    shutil.copytree(fixture, root)
    before = {name: snapshot(root / name) for name in LEGACY if (root / name).exists()}
    hashes = {name: digest(root / name) for name in before}
    with server(str(binary), env_for(root)) as (port, _):
        require((root / 'konae.sqlite').exists(), 'Startup did not create konae.sqlite')
        if binary.name == 'konae':
            verify(port, model)
    compare_migration(before, root / 'konae.sqlite')
    require(all((root / name).exists() and digest(root / name) == hash_ for name, hash_ in hashes.items()),
            'Migration changed or removed a legacy original')
    with closing(sqlite3.connect(root / 'konae.sqlite')) as db:
        try:
            db.execute("INSERT INTO fixture_events VALUES(2, 'forbidden')")
        except sqlite3.IntegrityError:
            pass
        else:
            raise AssertionError('Migration lost trigger enforcement')
    archive = root.parent / (root.name + '-originals')
    archive.mkdir()
    for name in LEGACY:
        for suffix in ('', '-wal', '-shm'):
            if (root / (name + suffix)).exists():
                shutil.move(root / (name + suffix), archive / (name + suffix))
    with server(str(binary), env_for(root)) as (port, _):
        if binary.name == 'konae':
            cookie = verify(port, model)
            save_sources(port, cookie, CONTENT + ' after restart')
            installation.request(port, '/_konae/owner/recover', {'email': EMAIL},
                           {'Host': 'localhost', 'Cookie': cookie})
    require(not any((root / name).exists() for name in LEGACY), 'Restart recreated a legacy database')


def interrupted(binary, fixture, model, root):
    shutil.copytree(fixture, root)
    hashes = {name: digest(root / name) for name in LEGACY if (root / name).exists()}
    # The lock holds migration inside the copy, without a production failpoint.
    with closing(sqlite3.connect(root / 'mcp.sqlite')) as blocker:
        blocker.execute('PRAGMA journal_mode=DELETE')
        blocker.execute('BEGIN EXCLUSIVE')
        hashes['mcp.sqlite'] = digest(root / 'mcp.sqlite')
        with open(root.parent / (root.name + '.log'), 'wb') as log:
            proc = subprocess.Popen([str(binary)], env=env_for(root), stdout=log, stderr=log)
            try:
                installation.wait(lambda: (root / '.konae-migration.sqlite').exists() or proc.poll() is not None,
                            'Migration did not create its temporary database', 15)
                require(proc.poll() is None, 'Process exited before migration interruption')
                proc.kill()
                proc.wait(timeout=10)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
        blocker.rollback()
    require(all(digest(root / name) == hash_ for name, hash_ in hashes.items()), 'Interrupted migration changed originals')
    with server(str(binary), env_for(root)) as (port, _):
        if binary.name == 'konae':
            verify(port, model)
    require((root / 'konae.sqlite').exists(), 'Migration did not resume')


def s3_env(root, endpoint, bootstrap=False):
    parsed = urlsplit(os.environ.get('KONAE_TEST_S3_ENDPOINT', ''))
    require(parsed.scheme == 'http' and parsed.hostname in ('127.0.0.1', 'localhost'),
            'S3 cases require a loopback test endpoint from with-minio.py')
    require(os.environ.get('KONAE_TEST_S3_BUCKET') == 'konae-test', 'S3 cases require the disposable konae-test bucket')
    env = env_for(root)
    for key in ('BUCKET', 'ACCESS_KEY', 'SECRET_KEY'):
        env['KONAE_STORAGE_S3_' + key] = os.environ['KONAE_TEST_S3_' + key]
    env.update(KONAE_STORAGE_S3_ENDPOINT=endpoint, KONAE_STORAGE_S3_PATH_STYLE='1',
               KONAE_STORAGE_SECRET='synthetic-installation-test-secret-at-least-32-bytes')
    if bootstrap:
        env['KONAE_STORAGE_BOOTSTRAP'] = '1'
    return env


def publish_app(port, cookie, app_id, *, save_draft=True):
    rpc(port, cookie, 'project_create', {'projectId': app_id, 'name': app_id, 'slug': app_id.replace('_', '-')})
    inspected = rpc(port, cookie, 'project_inspect', {'projectId': app_id})
    project = {'id': app_id, 'name': app_id, 'slug': app_id.replace('_', '-'),
               'manifest': {'version': 1, 'visibility': 'public'},
               'files': {'schema.sql': smoke.SCHEMA, 'actions.json': json.dumps(smoke.ACTION_DOCUMENT),
                         'index.html': '<!doctype html><html><head><script type="module" src="./app.js"></script></head><body><main>Published ' + app_id + '</main></body></html>',
                         'app.js': 'document.body.dataset.ready = "true";'}}
    release = {'project': project, 'visibility': 'public', 'initialSignupPolicy': smoke.OPEN_SIGNUP,
               'initialModules': {'actions': {'on': True}, 'auth': {'on': True}, 'files': {'on': True}},
               'artifact': {'version': 1, 'entrypoint': 'index.html',
                            'files': {'index.html': '<main>Published ' + app_id + '</main>'}}}
    transfer = smoke.upload(port, 'localhost', cookie, json.dumps(release).encode(), app_id)
    plan = rpc(port, cookie, 'release_plan', {'transferId': transfer,
                                           'observedSourcesRevision': inspected['sourcesRevision']})
    receipt = rpc(port, cookie, 'release_apply', {'planId': plan['planId']})
    require(rpc(port, cookie, 'project_inspect', {'projectId': app_id})['deployment'], 'Publish has no deployment')
    host = receipt['hostname']
    sessions = [smoke.app_account(port, host, email)[1] for email in smoke.ACCOUNTS]
    body = ('Private bytes ' + app_id).encode()
    file_id = smoke.upload_private(port, host, sessions[0], app_id + '.txt', body)
    smoke.runtime_call(port, host, sessions[0], 'entries.add',
                        {'key': app_id, 'fileId': file_id, 'body': app_id})
    if save_draft:
        draft, revision = save_sources(port, cookie, 'Unpublished ' + app_id, app_id)
    else:
        draft, revision = read_sources(port, cookie, app_id)
    return {'id': app_id, 'host': host, 'file': file_id, 'body': body,
            'draft': draft, 'revision': revision, 'release': release}


def verify_apps(port, models, owner=False):
    sessions = []
    for model in models:
        host, app_id = model['host'], model['id']
        first = smoke.app_login(port, host, smoke.ACCOUNTS[0])[1]
        second = smoke.app_login(port, host, smoke.ACCOUNTS[1])[1]
        rows = smoke.runtime_call(port, host, first, 'entries.mine', {})
        require(sorted(r['idempotency_key'] for r in rows) == sorted(model.get('keys', [app_id])),
                'App rows crossed an isolation boundary')
        require(smoke.runtime_call(port, host, second, 'entries.mine', {}) == [], 'Different app user read a row')
        require(smoke.app_request(port, host, '/_konae/files/' + model['file'], cookie=first)[0] == model['body'],
                'Private file bytes changed')
        for cookie in (None, second):
            try:
                smoke.app_request(port, host, '/_konae/files/' + model['file'], cookie=cookie)
            except HTTPError as error:
                require(error.code in (401, 403, 404), 'File denial returned an unrelated status')
            else:
                raise AssertionError('Private file readable by guest or another user')
        page = smoke.app_request(port, host, '/')[0]
        require(('Published ' + app_id).encode() in page, 'Published build changed')
        require(b'Unpublished ' not in page, 'Recovery activated the draft')
        if model.get('late_user'):
            late = model['late_user']
            identity, session = smoke.app_login(port, host, late['email'])
            require(identity == late['id'], 'Recovery changed the account created after S3 enrollment')
            rows = smoke.runtime_call(port, host, session, 'entries.mine', {})
            require([r['idempotency_key'] for r in rows] == [app_id + '_late'], 'Late account lost its row')
            require(smoke.app_request(port, host, '/_konae/files/' + late['file'], cookie=session)[0] == late['body'],
                    'Recovery lost private bytes uploaded after S3 enrollment')
            try:
                smoke.app_request(port, host, '/_konae/files/' + late['file'], cookie=first)
            except HTTPError as error:
                require(error.code in (401, 403, 404), 'Late private file denial returned unrelated status')
            else:
                raise AssertionError('The initial user read a later user private file')
        sessions.append(first)
    for i, model in enumerate(models if len(models) == 2 else []):
        try:
            smoke.app_request(port, model['host'], '/_konae/files/' + model['file'], cookie=sessions[1-i])
        except HTTPError as error:
            require(error.code in (401, 403, 404), 'Cross-app denial returned unrelated status')
        else:
            raise AssertionError('A session from another app read private bytes')
    if owner:
        cookie = login(port)
        for model in models:
            source, revision = read_sources(port, cookie, model['id'])
            require(source['files'] == model['draft']['files'] and revision == model['revision'], 'Draft changed')
            if model.get('module_state'):
                state = rpc(port, cookie, 'modules_read', {'projectId': model['id']})['modules']['seo']['state']
                require(state == model['module_state'], 'Recovered module state differs from its read-back')


def app_campaign(args, root, report):
    live = root / 'two-apps'
    live.mkdir()
    models = []
    gate = S3Gate(os.environ['KONAE_TEST_S3_ENDPOINT']).start() if args.s3_app_profile else None
    def published():
        env = s3_env(live, gate.endpoint, True) if gate else env_for(live)
        with server(args.konae, env) as (port, proc):
            cookie = smoke.owner_cookie(port)
            require(rpc(port, cookie, 'session_inspect', {})['can']['publish'], 'Owner cannot publish')
            for app_id in ('installation_alpha', 'installation_beta'):
                models.append(publish_app(port, cookie, app_id))
            verify_apps(port, models, owner=True)
            if gate:
                for model in models:
                    session = smoke.app_login(port, model['host'], smoke.ACCOUNTS[0])[1]
                    key = model['id'] + '_after_s3'
                    smoke.runtime_call(port, model['host'], session, 'entries.add',
                                        {'key': key, 'fileId': model['file'], 'body': key})
                    model['keys'] = [model['id'], key]
                    email = 'late@recovery.test'
                    identity, late_session = smoke.app_account(port, model['host'], email)
                    payload = ('Private bytes after S3 enrollment ' + model['id']).encode()
                    file_id = smoke.upload_private(port, model['host'], late_session, 'late.txt', payload)
                    smoke.runtime_call(port, model['host'], late_session, 'entries.add',
                                        {'key': model['id'] + '_late', 'fileId': file_id, 'body': model['id']})
                    model['late_user'] = {'email': email, 'id': identity, 'file': file_id, 'body': payload}
            if args.module_change:
                for model in models:
                    before = rpc(port, cookie, 'modules_read', {'projectId': model['id']})['modules']['seo']['state']
                    rpc(port, cookie, 'module_set', {'projectId': model['id'], 'module': 'seo', 'on': True,
                        'options': {'canonical': 'hostname'}, 'expected': before})
                    observed = rpc(port, cookie, 'modules_read', {'projectId': model['id']})['modules']['seo']['state']
                    require(observed['on'] and observed['canonical'] == 'hostname', 'Module write failed read-back')
                    model['module_state'] = observed
                    draft, model['revision'] = read_sources(port, cookie, model['id'])
                    require(draft['files'] == model['draft']['files'], 'Module change replaced the saved draft')
            if gate:
                verify_apps(port, models, owner=True)
                proc.kill()
    name = 'two_apps/s3_live_publish_draft_isolation' if gate else 'two_apps/local_publish_draft_isolation'
    ok, _ = report.run(name, published)
    if not ok:
        if gate:
            gate.open()
            gate.close()
        return
    if args.s3_app_profile:
        binary = getattr(args, args.s3_app_profile)
        try:
            shutil.rmtree(live)
            recovered = root / 'two-apps-recovered'
            recovered.mkdir()
            def recover_pending():
                with start_recovered(binary, s3_env(recovered, gate.endpoint), recovered):
                    for model in models:
                        with closing(sqlite3.connect((recovered / 'apps' / model['id'] / 'data/database.sqlite').as_uri()
                                                     + '?mode=ro', uri=True)) as db:
                            require(sorted(r[0] for r in db.execute('SELECT idempotency_key FROM entries'))
                                    == sorted(model['keys'] + [model['id'] + '_late']), 'Recovered app rows differ')
                        identity = recovered / 'apps' / model['id'] / 'data/identity.sqlite'
                        with closing(sqlite3.connect(identity.as_uri() + '?mode=ro', uri=True)) as db:
                            late_id = db.execute('SELECT id FROM app_users WHERE email=?',
                                                 [model['late_user']['email']]).fetchone()
                            require(late_id == (model['late_user']['id'],), 'Recovered identity lost the later account')
                        require(not (recovered / 'apps' / model['id'] / 'dist/index.html').exists(),
                                'S3 unexpectedly depended on a persisted build')
                        if model.get('module_state'):
                            settings = json.loads((recovered / 'apps' / model['id'] / 'konae.json').read_text())
                            require(settings['modules']['seo'] == model['module_state'], 'Recovered folder lost module state')
            ok, _ = report.run(binary.name + '/two_apps_empty_disk_pending_build', recover_pending)
            if not ok:
                return
            def rebuild():
                for model in models:
                    build_folder = root / (model['id'] + '-published-build')
                    time.sleep(16)
                    result = subprocess.run([str(binary), 'rebuild', '--app', model['id'], '--sources-out', str(build_folder)],
                                            env=s3_env(recovered, gate.endpoint), capture_output=True, timeout=90)
                    require(result.returncode == 0, result.stderr.decode(errors='replace'))
                    require((build_folder / 'app/index.html').read_text() == model['release']['project']['files']['index.html'],
                            'Rebuild exported the draft instead of the published sources')
                    built = subprocess.run([args.bun, 'run', 'konae', '--', 'build', '--dir', str(build_folder)],
                                           cwd=ROOT, env=env_for(build_folder), capture_output=True, timeout=120)
                    require(built.returncode == 0, built.stderr.decode(errors='replace') + built.stdout.decode(errors='replace'))
                    time.sleep(16)
                    installed = subprocess.run([str(binary), 'rebuild', '--app', model['id'], '--folder', str(build_folder)],
                                               env=s3_env(recovered, gate.endpoint), capture_output=True, timeout=90)
                    require(installed.returncode == 0, installed.stderr.decode(errors='replace'))
                with start_recovered(binary, s3_env(recovered, gate.endpoint), recovered) as (port, _):
                    verify_apps(port, models, owner=args.s3_app_profile == 'konae')
            report.run(binary.name + '/two_apps_rebuild_keeps_draft_rows_private_files', rebuild)
        finally:
            gate.open()
            gate.close()
        return
    for binary in (args.konae, args.kernel):
        copied = root / (binary.name + '-portable')
        copied.mkdir()
        shutil.copytree(live / 'apps', copied / 'apps')
        def portable():
            with server(binary, env_for(copied)) as (port, _):
                verify_apps(port, models)
            snap = snapshot(copied / 'konae.sqlite')
            require('entries' not in snap['rows'], 'App rows leaked into installation storage')
        report.run(binary.name + '/two_app_folders_portable', portable)


def second_writer(binary, env, root):
    root.mkdir()
    with (root.parent / 'second-writer.log').open('wb') as log:
        proc = subprocess.Popen([str(binary)], env=dict(env, KONAE_DATA_DIR=str(root),
                                  KONAE_KERNEL_PORT=str(smoke.reserve_port())), stdout=log, stderr=log)
        try:
            proc.wait(timeout=40)
            require(proc.returncode != 0, 'Second writer exited successfully')
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
    log_text = (root.parent / 'second-writer.log').read_text(errors='replace').lower()
    require(any(word in log_text for word in ('lease', 'writer', 'precondition', '412')), 'Second writer failed for unrelated reason')


def historical(binary, root):
    live, copies = root / 'live', root / 'copies'
    live.mkdir(parents=True)
    with server(binary, env_for(live)) as (port, _):
        model = seed(port)
    with closing(sqlite3.connect(live / 'konae.sqlite')) as db:
        require(db.execute('SELECT count(*) FROM jobs').fetchone()[0] > 0, 'Fixture did not enqueue mail')
        db.execute("UPDATE jobs SET state='pending',next_attempt_at=4102444800000,leased_until=NULL")
        db.commit()
    env = dict(env_for(live), KONAE_COPY_DIR=str(copies), KONAE_COPY_INTERVAL_SECONDS='3600')
    with server(binary, env) as (port, _):
        reports = installation.wait(lambda: installation.complete(port), 'Historical copy did not finish', 45)
        copy_id = reports[0]['lastCopyId']
        cookie = login(port)
        save_sources(port, cookie, 'Later source which must not enter the earlier copy')
    restored = root / 'restored'
    result = subprocess.run([str(binary), 'restore', '--from', str(copies), '--copy', copy_id],
                             env=env_for(restored), capture_output=True, timeout=60)
    require(result.returncode == 0, result.stderr.decode(errors='replace'))
    with closing(sqlite3.connect((restored / 'konae.sqlite').as_uri() + '?mode=ro', uri=True)) as db:
        require(db.execute("SELECT count(*) FROM jobs WHERE state='pending'").fetchone()[0] == 0,
                'Historical restore left mail eligible for blind resend')
        require(db.execute("SELECT count(*) FROM jobs WHERE state='failed' AND error_kind='restored'").fetchone()[0] > 0,
                'Historical restore lost the retired mail receipt')
        require(db.execute('SELECT count(*) FROM app_sessions').fetchone()[0] == 0, 'Historical restore retained owner sessions')
    with server(binary, env_for(restored)) as (port, _):
        verify(port, {k: v for k, v in model.items() if k != 'token_id'})
    return {'copy': copy_id}


def large_store(binary, root):
    root.mkdir()
    with server(binary, env_for(root)) as (port, _):
        model = seed(port)
    with closing(sqlite3.connect(root / 'konae.sqlite')) as db:
        db.executescript("""CREATE TABLE fixture_padding(bytes BLOB);
            INSERT INTO fixture_padding VALUES(zeroblob(68157440));
            CREATE TABLE fixture_session_growth(bytes BLOB);
            CREATE TRIGGER fixture_grow_session AFTER INSERT ON app_sessions
            BEGIN INSERT INTO fixture_session_growth VALUES(zeroblob(1048576)); END;""")
        db.execute('VACUUM')
    require((root / 'konae.sqlite').stat().st_size > 64 * 1024 * 1024, 'Fixture did not exceed the identity-only quota')
    with server(binary, env_for(root)) as (port, _):
        verify(port, model)
    with closing(sqlite3.connect((root / 'konae.sqlite').as_uri() + '?mode=ro', uri=True)) as db:
        require(db.execute('SELECT count(*) FROM fixture_session_growth').fetchone()[0] > 0,
                'Owner authentication could not grow the shared database above 64 MiB')


def s3_history(args, root):
    binary = getattr(args, args.history_profile)
    live = root / 'history-live'
    live.mkdir()
    with S3Gate(os.environ['KONAE_TEST_S3_ENDPOINT']) as gate:
        target = s3_env(live, gate.endpoint, True)
        target["KONAE_COPY_INTERVAL_SECONDS"] = "5"
        with server(args.konae, target) as (port, _):
            model = seed(port)
            first = installation.wait(lambda: installation.complete(port), 'First S3 copy did not finish', 60)
            previous = next(item['lastCopyId'] for item in first if item['kind'] == 's3')
        target.pop("KONAE_STORAGE_BOOTSTRAP")
        with start_recovered(args.konae, target, live) as (port, _):
            cookie = verify(port, model)
            def next_copy():
                complete = installation.complete(port)
                if complete and any(item['kind'] == 's3' and item['lastCopyId'] != previous for item in complete):
                    return complete
                return None
            reports = installation.wait(next_copy, 'S3 historical copy did not finish after fixture writes', 60)
            target = next(item for item in reports if item['kind'] == 's3')
            copy_id = target['lastCopyId']
            save_sources(port, cookie, 'Later source in the live S3 head')
            later = publish_app(port, cookie, 'historical_later_app') if args.history_later_app else None
        restored = live if args.history_later_app else root / 'history-restored'
        time.sleep(16)
        command = [str(binary), 'restore', '--from', 's3://konae-test/copies', '--copy', copy_id]
        restore_env = s3_env(restored, gate.endpoint)
        if args.interrupt_history:
            restore_env['KONAE_TEST_HISTORICAL_RESTORE_STOP_AFTER_STORE'] = '1'
        result = subprocess.run(command, env=restore_env, capture_output=True, timeout=120)
        if args.interrupt_history:
            require(result.returncode != 0 and b'Injected historical restore interruption' in result.stderr,
                    'Historical interruption did not occur; this case requires binaries built with feature testing')
        else:
            require(result.returncode == 0, result.stderr.decode(errors='replace'))
        if later and not args.interrupt_history:
            with start_recovered(binary, s3_env(restored, gate.endpoint), restored) as (port, _):
                if args.history_profile == 'konae':
                    cookie = verify(port, {k: v for k, v in model.items() if k != 'token_id'})
                    projects = rpc(port, cookie, 'projects_list', {})['projects']
                    require(later['id'] not in {p['project']['id'] for p in projects}, 'Historical catalog retained a newer app')
                try:
                    body, _ = smoke.app_request(port, later['host'], '/')
                except HTTPError as error:
                    require(error.code in (404, 421), 'Orphan app returned an unrelated refusal')
                else:
                    raise AssertionError('A stale local folder served an app absent from the historical catalog: '
                                         + repr(body[:500]))
        for directory in {live, restored}:
            shutil.rmtree(directory)
        empty = root / 'history-empty'
        empty.mkdir()
        if args.interrupt_history:
            time.sleep(16)
            resumed = subprocess.run([str(binary)], env=s3_env(empty, gate.endpoint),
                                     capture_output=True, timeout=90)
            require(resumed.returncode != 0 and b'Historical restore completed. Restart before serving' in resumed.stderr,
                    'Interrupted restore did not finish and refuse traffic until a second startup')
        if args.history_profile == 'kernel':
            with start_recovered(binary, s3_env(empty, gate.endpoint), empty):
                with closing(sqlite3.connect((empty / 'konae.sqlite').as_uri() + '?mode=ro', uri=True)) as db:
                    require(db.execute('PRAGMA integrity_check').fetchone()[0] == 'ok', 'Kernel recovered invalid history')
        with start_recovered(args.konae, s3_env(empty, gate.endpoint), empty) as (port, _):
            verify(port, {k: v for k, v in model.items() if k != 'token_id'})
            if later:
                projects = rpc(port, login(port), 'projects_list', {})['projects']
                require(later['id'] not in {p['project']['id'] for p in projects}, 'Cold recovery resurrected a newer app')


@contextmanager
def start_recovered(binary, env, root):
    deadline = time.monotonic() + 45
    with ExitStack() as running:
        while True:
            try:
                started = running.enter_context(server(binary, dict(env, KONAE_DATA_DIR=str(root))))
                break
            except ServerExited as error:
                cause = str(error).rstrip().rsplit('\n', 1)[-1].rsplit(': ', 1)[-1].strip()
                if (cause != 'Durable database already has a writer.'
                        or time.monotonic() >= deadline):
                    raise
                time.sleep(.5)
        yield started


def s3_campaign(args, root, report):
    gate = S3Gate(os.environ['KONAE_TEST_S3_ENDPOINT']).start()
    first = root / 's3-original'
    first.mkdir()
    model = None
    try:
        def initial():
            nonlocal model
            with server(str(args.konae), s3_env(first, gate.endpoint, True)) as (port, proc):
                model = seed(port)
                verify(port, model)
                proc.kill()
            require(any(smoke.conditional_put(e) for e in gate.observe()), 'No conditional S3 write observed')
        ok, _ = report.run('s3/konae/confirmed_owner_project_conversation_sources', initial)
        if not ok:
            for name in ('empty_directory', 'outage', 'ambiguous', 'second_writer', 'kernel_empty_directory'):
                report.record('s3/' + name, 'not_run', 'Confirmed S3 fixture failed')
            return
        shutil.rmtree(first)
        restored = root / 's3-restored'
        restored.mkdir()
        def restore_and_faults():
            with start_recovered(args.konae, s3_env(restored, gate.endpoint), restored) as (port, proc):
                cookie = verify(port, model)
                report.record('s3/konae/empty_directory', 'passed')
                report.run('s3/konae/second_writer', lambda: second_writer(
                    args.konae, s3_env(root / 'second-writer', gate.endpoint), root / 'second-writer'))
                pointer = smoke.last_confirmed_pointer(gate.observe())
                start = len(gate.observe())
                gate.arm(pointer, 'unavailable')
                refused = False
                try:
                    rpc(port, cookie, 'project_create', {'projectId': 'outage_write', 'name': 'Outage', 'slug': 'outage'})
                except (AssertionError, HTTPError, OSError):
                    refused = True
                finally:
                    gate.open()
                require(refused, 'S3 outage returned success for a durable project write')
                require(any(e.get('status') == 503 and e['path'] == pointer for e in gate.observe()[start:]),
                        'Write refused before reaching the injected S3 outage')
                report.record('s3/konae/outage_refused', 'passed')
                proc.kill()
        ok, _ = report.run('s3/konae/restore_and_outage', restore_and_faults)
        if not ok:
            return
        ambiguous = root / 's3-ambiguous'
        ambiguous.mkdir()
        def ambiguous_write():
            with start_recovered(args.konae, s3_env(ambiguous, gate.endpoint), ambiguous) as (port, proc):
                cookie = verify(port, model)
                observed = rpc(port, cookie, 'projects_list', {})['projects']
                require('outage_write' not in {p['project']['id'] for p in observed}, 'Rejected outage write persisted')
                pointer = smoke.last_confirmed_pointer(gate.observe())
                gate.arm(pointer, 'after', require_other_put=True)
                with ThreadPoolExecutor(1) as executor:
                    write = executor.submit(conversation_request, port, cookie, '',
                                            {'id': 'ambiguous_write', 'formatVersion': 1,
                                             'piVersion': '1.5.2', 'registryVersion': '1',
                                             'title': 'Committed before response loss'})
                    try:
                        require(gate.reached.wait(15), 'No successful S3 commit reached the lost-response gate')
                        require(not write.done(), 'Client received success before the held S3 response')
                        proc.kill()
                        proc.wait(timeout=10)
                    finally:
                        gate.abort()
                    try:
                        write.result(timeout=35)
                    except (AssertionError, HTTPError, OSError):
                        pass
                    else:
                        raise AssertionError('Killed writer unexpectedly returned success')
                gate.open()
        ok, _ = report.run('s3/konae/commit_response_lost', ambiguous_write)
        if ok:
            final = root / 's3-final'
            final.mkdir()
            def reconcile():
                with start_recovered(args.konae, s3_env(final, gate.endpoint), final) as (port, _):
                    cookie = verify(port, model)
                    observed = conversation_request(port, cookie, '/ambiguous_write')
                    require(observed['id'] == 'ambiguous_write' and observed['title'] == 'Committed before response loss',
                            'Confirmed ambiguous conversation did not recover')
            report.run('s3/konae/reconcile_without_retry', reconcile)
        kernel_root = root / 's3-kernel'
        kernel_root.mkdir()
        def kernel_restore():
            with start_recovered(args.kernel, s3_env(kernel_root, gate.endpoint), kernel_root):
                snap = snapshot(kernel_root / 'konae.sqlite')
                require(any(PROJECT in row for row in snap['rows']['projects'][1]), 'Kernel lost installation projects')
        report.run('s3/kernel/empty_directory', kernel_restore)
    finally:
        gate.open()
        gate.close()
        events = [{key: event[key] for key in ('method', 'path', 'status', 'response_dropped', 'aborted') if key in event}
                  for event in gate.observe()]
        report.path.with_suffix('.s3-events.json').write_text(json.dumps(events, indent=2) + '\n')


def source_outage(args, root, report):
    with S3Gate(os.environ['KONAE_TEST_S3_ENDPOINT']) as gate:
        live = root / 'source-outage'
        live.mkdir()
        with server(args.konae, s3_env(live, gate.endpoint, True)) as (port, proc):
            model = seed(port)
            cookie = verify(port, model)
            paths = [event['path'] for event in gate.observe()
                     if event['method'] == 'PUT' and '/sources/' in event['path']]
            require(paths, 'Fixture did not upload any immutable source object')
            source_prefix = urlsplit(paths[-1]).path.rsplit('/', 1)[0] + '/'

            def matches_source_object(path):
                return urlsplit(path).path.startswith(source_prefix)

            start = len(gate.observe())
            gate.arm(matches_source_object, 'unavailable')
            refused = False
            try:
                save_sources(port, cookie, 'This source must not become the confirmed revision')
            except (AssertionError, HTTPError, OSError):
                refused = True
            finally:
                gate.open()
            require(refused, 'Source object outage returned success')
            require(any(event['method'] == 'PUT' and event.get('status') == 503
                        and matches_source_object(event['path'])
                        for event in gate.observe()[start:]), 'Source outage was not reached')
            verify(port, model)
            proc.kill()
        shutil.rmtree(live)
        recovered = root / 'source-outage-recovered'
        recovered.mkdir()
        with start_recovered(args.konae, s3_env(recovered, gate.endpoint), recovered) as (port, _):
            verify(port, model)
        events = [{key: event[key] for key in ('method', 'path', 'status') if key in event}
                  for event in gate.observe()]
        report.path.with_suffix('.s3-events.json').write_text(json.dumps(events, indent=2) + '\n')


def storage_conversion(args, root):
    live = root / 'legacy-storage'
    live.mkdir()
    history = root / 'original-copies'
    app_id = 'conversion_fixture'
    endpoint = os.environ['KONAE_TEST_S3_ENDPOINT']
    target = s3_env(live, endpoint)
    legacy = dict(env_for(live), KONAE_COPY_DIR=str(history), KONAE_COPY_INTERVAL_SECONDS='1')
    with server(args.konae, legacy) as (port, _):
        cookie = smoke.owner_cookie(port)
        model = publish_app(port, cookie, app_id, save_draft=False)
        verify = lambda: any((copy / 'apps' / app_id / 'data/database.sqlite').is_file()
                             for copy in history.iterdir() if (copy / 'manifest.json').is_file())
        installation.wait(verify, 'No original copy includes the fixture app', 60)
    original_copy = next(copy for copy in history.iterdir()
                         if (copy / 'manifest.json').is_file()
                         and (copy / 'apps' / app_id / 'data/database.sqlite').is_file())
    fixture_settings = {key: value for key, value in os.environ.items() if key.startswith('KONAE_TEST_S3_')}
    legacy = smoke.durability_settings(dict(legacy, **fixture_settings), app_id=app_id, bootstrap=False)
    target['KONAE_STORAGE_SECRET'] = legacy['KONAE_DURABILITY_SECRET']
    with server(args.konae, dict(legacy, KONAE_DURABILITY_BOOTSTRAP='1')) as (port, _):
        cookie = login(port)
        model['draft'], model['revision'] = save_sources(port, cookie, 'Unpublished converted draft', app_id)
    time.sleep(16)
    command = [str(args.konae), 'storage-convert']
    result = subprocess.run(command, env=legacy, capture_output=True, timeout=180)
    require(result.returncode == 0, result.stderr.decode(errors='replace'))
    require(original_copy.is_dir(), 'Conversion removed an original copy')
    result = subprocess.run(command, env=legacy, capture_output=True, timeout=30)
    require(result.returncode == 0, 'Completed conversion did not read back idempotently')
    time.sleep(16)
    with start_recovered(args.konae, target, live) as (port, _):
        verify_apps(port, [model], owner=True)
    time.sleep(16)
    config_bytes = b'{"version":1,"clients":[]}\n'
    (live / 'mcp-app-clients.json').write_bytes(config_bytes)
    saved = subprocess.run([str(args.konae), 'storage-config-save'], env=target, capture_output=True, timeout=90)
    require(saved.returncode == 0, saved.stderr.decode(errors='replace'))
    time.sleep(16)
    cold = root / 'converted-empty'
    cold.mkdir()
    with start_recovered(args.konae, dict(target, KONAE_DATA_DIR=str(cold)), cold) as (port, _):
        require((cold / 'mcp-app-clients.json').read_bytes() == config_bytes, 'Cold recovery lost updated configuration')
        cookie = login(port)
        source, revision = read_sources(port, cookie, app_id)
        require(source['files'] == model['draft']['files'] and revision == model['revision'],
                'Cold conversion lost sources or their revision')
        with closing(sqlite3.connect((cold / 'apps' / app_id / 'data/database.sqlite').as_uri() + '?mode=ro', uri=True)) as db:
            require(db.execute('SELECT idempotency_key FROM entries').fetchall() == [(app_id,)], 'Cold conversion lost app rows')
    restored = subprocess.run([str(args.konae), 'verify-history', '--from', 's3://konae-test/copies', '--copy', original_copy.name],
                              env=target, capture_output=True, timeout=90)
    require(restored.returncode == 0, restored.stderr.decode(errors='replace') + restored.stdout.decode(errors='replace'))


def publication_import(args, root):
    live = root / 'publication-import'
    live.mkdir()
    target = s3_env(live, os.environ['KONAE_TEST_S3_ENDPOINT'], True)
    target['KONAE_COPY_INTERVAL_SECONDS'] = '5'
    app_id = 'import_publication'
    with server(args.konae, target) as (port, _):
        reports = installation.wait(lambda: installation.complete(port), 'First copy after bootstrap did not finish', 60)
        require(any(report['kind'] == 's3' for report in reports), 'Bootstrap did not write an S3 copy')
        cookie = smoke.owner_cookie(port)
        model = publish_app(port, cookie, app_id, save_draft=False)
        release = model['release']
        release.pop('initialModules')
        release.pop('initialSignupPolicy')
        release['project']['name'] = 'Imported publication'
        release['project']['files']['index.html'] = '<main>Imported publication</main>'
        release['artifact']['files']['index.html'] = '<main>Imported publication</main>'
        transfer = smoke.upload(port, 'localhost', cookie, json.dumps(release).encode(), app_id)
        receipt = rpc(port, cookie, 'project_import', {'projectId': app_id, 'replace':'sources', 'transferId':transfer})
        require(receipt['imported'], 'Import did not confirm')
        require(b'Imported publication' in smoke.app_request(port, model['host'], '/')[0],
                'The previous build is still served after import')
        source, revision = read_sources(port, cookie, app_id)
        require(source['files']['index.html'] == release['project']['files']['index.html'] and revision > model['revision'],
                'The import did not confirm its source reference and revision')
        rpc(port, cookie, 'transfer_cancel', {'transferId': transfer})
        candidate = root / 'incoming.sqlite'
        original = live / 'apps' / app_id / 'data/database.sqlite'
        with closing(sqlite3.connect(original.as_uri() + '?mode=ro', uri=True)) as db, closing(sqlite3.connect(candidate)) as incoming:
            before_rows = db.execute('SELECT body FROM entries').fetchall()
            db.backup(incoming)
            incoming.execute("UPDATE entries SET body='Imported rows'")
            incoming.commit()
        payload = candidate.read_bytes()
        content = {'name': 'database', 'size': len(payload), 'sha256': hashlib.sha256(payload).hexdigest()}
        upload = rpc(port, cookie, 'transfer_begin', {'size': content['size'], 'sha256': content['sha256'], 'projectId': app_id, 'component': 'database'})
        for offset in range(0, len(payload), upload['chunkBytes']):
            part = payload[offset:offset + upload['chunkBytes']]
            rpc(port, cookie, 'transfer_write', {'transferId': upload['transferId'], 'offset': offset,
                                                 'data': base64.b64encode(part).decode()})
        rpc(port, cookie, 'transfer_complete', {'transferId': upload['transferId']})
        release['project']['files']['schema.sql'] += ' CREATE TABLE IF NOT EXISTS imported_table (value TEXT);'
        release['project']['files']['index.html'] = '<main>Combined import</main>'
        release['artifact']['files']['index.html'] = '<main>Combined import</main>'
        transfer = smoke.upload(port, 'localhost', cookie, json.dumps(release).encode(), app_id)
        package = {'manifest': {'format': 'konae-package', 'version': 1, 'visibility': 'public',
                                'projectId': app_id, 'deploymentId': app_id, 'contents': [content]},
                   'components': {'database': upload['transferId']}}
        receipt = rpc(port, cookie, 'project_import', {'projectId': app_id, 'replace': 'both',
                                                       'transferId': transfer, 'package': package})
        require(receipt['imported'], 'Combined import did not confirm')
        backup_id = receipt['backup']['id']
        require(b'Combined import' in smoke.app_request(port, model['host'], '/')[0],
                'Combined import did not serve its build')
        session = smoke.app_login(port, model['host'], smoke.ACCOUNTS[0])[1]
        rows = smoke.runtime_call(port, model['host'], session, 'entries.mine', {})
        require(len(rows) == 1 and rows[0]['body'] == 'Imported rows', 'Combined import did not activate its rows')
        source, revision = read_sources(port, cookie, app_id)
    cold = root / 'import-empty'
    cold.mkdir()
    copies = root / 'import-copies'
    recovered_env = dict(s3_env(cold, os.environ['KONAE_TEST_S3_ENDPOINT']),
                         KONAE_COPY_DIR=str(copies), KONAE_COPY_INTERVAL_SECONDS='5')
    with start_recovered(args.konae, recovered_env, cold) as (port, _):
        reports = installation.wait(lambda: installation.complete(port), 'First copy after recovery did not finish', 60)
        directory = next(report for report in reports if report['kind'] == 'directory')
        backup = copies / directory['lastCopyId'] / 'apps' / app_id / '.konae' / 'backups' / backup_id / 'database.sqlite'
        with closing(sqlite3.connect(backup.as_uri() + '?mode=ro', uri=True)) as db:
            require(db.execute('SELECT body FROM entries').fetchall() == before_rows,
                    'The first copy did not include the database from before import')
        live_backup = cold / 'apps' / app_id / '.konae' / 'backups' / backup_id
        require(not live_backup.exists(), 'Copy preparation wrote a backup payload to the app folder')
        cookie = login(port)
        source, observed = read_sources(port, cookie, app_id)
        require(source['files']['index.html'] == release['project']['files']['index.html'] and observed == revision,
                'Cold import recovered another revision')
        with closing(sqlite3.connect((cold / 'apps' / app_id / 'data/database.sqlite').as_uri() + '?mode=ro', uri=True)) as db:
            require(db.execute('SELECT idempotency_key, body FROM entries').fetchall() == [(app_id, 'Imported rows')],
                    'Import lost app data')
            require(db.execute('SELECT * FROM imported_table').fetchall() == [], 'Import lost its new schema')
        deleted = rpc(port, cookie, 'project_delete', {'projectId': app_id, 'name': 'Imported publication'})
        require(deleted['deleted'], 'Delete did not confirm')
        require(not rpc(port, cookie, 'projects_list', {})['projects'], 'Deleted project stayed in the owner catalog')
    erased = root / 'after-delete-empty'
    erased.mkdir()
    with start_recovered(args.konae, s3_env(erased, os.environ['KONAE_TEST_S3_ENDPOINT']), erased) as (port, _):
        require(not rpc(port, login(port), 'projects_list', {})['projects'], 'Recovery revived a deleted project')
        require(not (erased / 'apps' / app_id).exists(), 'Recovery revived a deleted app folder')


def publication_recovery(args, root):
    live = root / 'publication-live'
    recovered = root / 'publication-recovered'
    live.mkdir()
    recovered.mkdir()
    app_id = 'resume_publication'
    with S3Gate(os.environ['KONAE_TEST_S3_ENDPOINT']) as gate:
        with server(args.konae, s3_env(live, gate.endpoint, True)) as (port, proc):
            cookie = smoke.owner_cookie(port)
            model = publish_app(port, cookie, app_id, save_draft=False)
            release = model['release']
            release.pop('initialModules')
            release.pop('initialSignupPolicy')
            page = '<main>Publication without a response</main>'
            release['project']['name'] = 'Recovered publication'
            release['project']['files']['index.html'] = page
            release['artifact']['files']['index.html'] = page
            transfer = smoke.upload(port, 'localhost', cookie, json.dumps(release).encode(), app_id)
            plan = rpc(port, cookie, 'release_plan', {'transferId': transfer,
                'observedSourcesRevision': model['revision']})
            app_scope = f'/sqlite-wal/v1/{app_id}'
            # The writer reads back the new cut before it replaces the head.
            gate.arm(lambda path: urlsplit(path).path.endswith(f'{app_scope}/head'), 'after',
                     after_readback=f'/{os.environ["KONAE_TEST_S3_BUCKET"]}{app_scope}/app-cuts/')
            with ThreadPoolExecutor(1) as executor:
                applying = executor.submit(rpc, port, cookie, 'release_apply', {'planId': plan['planId']})
                try:
                    require(gate.reached.wait(25), 'Publication did not confirm the app head')
                    require(not applying.done(), 'Publication returned before the held S3 response')
                    proc.kill()
                    proc.wait(timeout=10)
                finally:
                    gate.abort()
                try:
                    applying.result(timeout=30)
                except (AssertionError, HTTPError, OSError):
                    pass
                else:
                    raise AssertionError('The interrupted publication returned a receipt')
            gate.open()
        shutil.rmtree(live)
        with start_recovered(args.konae, s3_env(recovered, gate.endpoint), recovered) as (port, _):
            cookie = login(port)
            first = rpc(port, cookie, 'release_apply', {'planId': plan['planId']})
            second = rpc(port, cookie, 'release_apply', {'planId': plan['planId']})
            require(first == second and first['projectName'] == 'Recovered publication',
                    'Recovery did not reconstruct and replay the receipt')
            # The replacement volume can replay the receipt before the old app leases expire.
            deadline = time.monotonic() + 45
            identity = f'aux-{hashlib.sha256(app_id.encode()).hexdigest()}-identity'
            while True:
                try:
                    source, revision = read_sources(port, cookie, app_id)
                    break
                except AssertionError as error:
                    if (f'Could not hold the durable writer for app {identity}.' not in str(error)
                            or time.monotonic() >= deadline):
                        raise
                    time.sleep(.5)
            require(source['files']['index.html'] == page and revision == model['revision'] + 1,
                    'Recovery did not apply the published source revision exactly once')
            installed = recovered / 'apps' / app_id / '.konae'
            pending = json.loads((installed / 'rebuild-pending.json').read_text())
            require(not pending.get('sourceVersionMismatch'), 'Recovered cut and catalogue disagree')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--konae', type=Path, required=True)
    parser.add_argument('--kernel', type=Path, required=True)
    parser.add_argument('--bun', default='bun', help='Executable used to build recovered published sources')
    parser.add_argument('--legacy-binary', type=Path)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--s3', action='store_true')
    parser.add_argument('--only-s3', action='store_true')
    parser.add_argument('--keep', action='store_true')
    parser.add_argument('--apps', action='store_true')
    parser.add_argument('--history', action='store_true')
    parser.add_argument('--s3-app-profile', choices=('konae', 'kernel'))
    parser.add_argument('--large-store', action='store_true')
    parser.add_argument('--s3-history', action='store_true')
    parser.add_argument('--history-profile', choices=('konae', 'kernel'), default='konae')
    parser.add_argument('--s3-source-outage', action='store_true')
    parser.add_argument('--module-change', action='store_true', help='Change SEO after saving a distinct draft, then recover both')
    parser.add_argument('--interrupt-history', action='store_true', help='Requires feature testing; stop after the installation image replacement')
    parser.add_argument('--history-later-app', action='store_true', help='Leave a newer app folder beside the historical restore and check it does not serve')
    parser.add_argument('--s3-conversion', action='store_true')
    parser.add_argument('--s3-publication-import', action='store_true')
    parser.add_argument('--s3-publication-recovery', action='store_true')
    args = parser.parse_args()
    s3_cases = (args.s3, args.s3_app_profile, args.s3_history, args.s3_source_outage,
                args.s3_conversion, args.s3_publication_import, args.s3_publication_recovery)
    if not (args.legacy_binary or args.apps or args.history or args.large_store or any(s3_cases)):
        parser.error('Select --legacy-binary, --s3, --apps, --history or --s3-app-profile')
    if args.only_s3 and not args.s3:
        parser.error('--only-s3 requires --s3')
    if args.interrupt_history and not args.s3_history:
        parser.error('--interrupt-history requires --s3-history')
    if args.history_later_app and (not args.s3_history or args.interrupt_history):
        parser.error('--history-later-app requires --s3-history without --interrupt-history')
    if args.module_change and not (args.apps or args.s3_app_profile):
        parser.error('--module-change requires --apps or --s3-app-profile')
    if sum(bool(flag) for flag in s3_cases) > 1:
        parser.error('Run installation and app S3 campaigns under separate with-minio.py invocations')
    if any(s3_cases):
        for key in ('ENDPOINT', 'BUCKET', 'ACCESS_KEY', 'SECRET_KEY'):
            if not os.environ.get('KONAE_TEST_S3_' + key):
                parser.error('S3 cases require the disposable environment from with-minio.py')
    args.konae = args.konae.resolve(strict=True)
    args.kernel = args.kernel.resolve(strict=True)
    report = Report(args.report.resolve())
    root = Path(tempfile.mkdtemp(prefix='konae-installation-integration-'))
    report.execution['fixtureRoot'] = str(root)
    (root / 'bin').mkdir()
    for profile in ('konae', 'kernel'):
        original = getattr(args, profile)
        stable = root / 'bin' / profile
        try:
            os.link(original, stable)
        except OSError:
            shutil.copy2(original, stable)
        report.binaries[profile] = {'path': str(original), 'sha256': digest(stable)}
        setattr(args, profile, stable)
    try:
        if args.legacy_binary and not args.only_s3:
            fixture = root / 'legacy'
            ok, model = report.run('legacy/fixture_http', lambda: legacy_fixture(args.legacy_binary.resolve(strict=True), fixture))
            if ok:
                for binary in (args.konae, args.kernel):
                    report.run(binary.name + '/migration_schema_rows_restart',
                               lambda b=binary: migrate(b, fixture, model, root / (b.name + '-migrate')))
                    report.run(binary.name + '/interrupted_migration',
                               lambda b=binary: interrupted(b, fixture, model, root / (b.name + '-interrupted')))
                    for kind in ('index', 'version'):
                        report.run(binary.name + '/refuse_schema_' + kind,
                                   lambda b=binary, k=kind: collision(b, fixture, root / (b.name + '-collision-' + k), k))
        else:
            report.record('legacy/migration', 'not_run', '--legacy-binary was not supplied or --only-s3 selected')
        if args.s3:
            s3_campaign(args, root, report)
        else:
            report.record('s3/campaign', 'not_run', '--s3 was not selected')
        if args.apps or args.s3_app_profile:
            app_campaign(args, root, report)
        if args.history:
            report.run('konae/historical_copy_and_retired_mail', lambda: historical(args.konae, root / 'history'))
        if args.large_store:
            report.run('konae/authentication_above_64_mib', lambda: large_store(args.konae, root / 'large-store'))
        if args.s3_history:
            case = 'interrupted_historical_restore' if args.interrupt_history else 'historical_restore'
            if args.history_later_app:
                case += '_with_stale_app_folder'
            report.run('s3/' + args.history_profile + '/' + case + '_survives_another_empty_disk', lambda: s3_history(args, root))
        if args.s3_source_outage:
            report.run('s3/konae/source_upload_outage_keeps_revision_and_bytes', lambda: source_outage(args, root, report))
        if args.s3_conversion:
            report.run('s3/legacy_conversion_keeps_current_data_and_history', lambda: storage_conversion(args, root))
        if args.s3_publication_import:
            report.run('s3/publication_import_confirms_sources_and_preserves_rows', lambda: publication_import(args, root))
        if args.s3_publication_recovery:
            report.run('s3/publication_recovers_the_receipt_after_app_cut', lambda: publication_recovery(args, root))
        if not args.s3_app_profile:
            report.record('s3/two_apps_and_rebuild', 'not_run', '--s3-app-profile was not selected')
        if not args.history:
            report.record('historical_copy_and_retired_mail', 'not_run', '--history was not selected')
        if not args.large_store:
            report.record('auth_database_above_64_mib', 'not_run', '--large-store was not selected')
        report.record('latest_s3_uncertain_external_delivery', 'not_run', 'No SMTP or Calls process-crash fixture in this script')
    finally:
        shutil.rmtree(root / 'bin')
        if args.keep:
            print('Fixture directory ' + str(root), flush=True)
        else:
            shutil.rmtree(root)
    return int(any(r['status'] == 'failed' for r in report.results))


if __name__ == '__main__':
    raise SystemExit(main())
