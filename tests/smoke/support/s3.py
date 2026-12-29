"""Forward signed S3 requests and interrupt selected requests for recovery drills."""
import time
from collections import Counter, defaultdict
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Lock, Thread
from urllib.parse import parse_qs, urlsplit


class S3Gate:
    def __init__(self, upstream):
        parsed = urlsplit(upstream)
        if parsed.scheme != "http" or parsed.hostname not in {"127.0.0.1", "localhost"}:
            raise ValueError("The S3 gate only forwards to a loopback HTTP endpoint.")
        self.host = parsed.hostname
        self.port = parsed.port
        self.prefix = parsed.path.rstrip("/")
        self.lock = Lock()
        self.delay = 0
        self.edit_body = None
        self.cut_next = None
        self.events = []
        self.path_matches = lambda path: False
        self.method = None
        self.stage = None
        self.require_other_put = False
        self.other_put_confirmed = False
        self.waiting_puts = []
        self.awaiting_readback = None
        self.uploaded_paths = set()
        self.reached = Event()
        self.release = Event()
        self.aborted = Event()

        gate = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            disable_nagle_algorithm = True

            def do_GET(self):
                self.forward()

            def do_HEAD(self):
                self.forward()

            def do_POST(self):
                self.forward()

            def do_PUT(self):
                self.forward()

            def do_DELETE(self):
                self.forward()

            def do_OPTIONS(self):
                self.forward()

            def forward(self):
                started = time.monotonic()
                if gate.delay:
                    time.sleep(gate.delay)
                size = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(size) if size else b""
                event = {"started": started, "method": self.command, "path": self.path,
                         "headers": {name: value for name, value in self.headers.items()
                                     if name.lower() not in {"authorization", "x-amz-security-token"}},
                         "body": body}
                with gate.lock:
                    counter = gate.record(event)
                    should_gate = (gate.path_matches(self.path) and gate.method in (None, self.command)
                                   and gate.stage is not None
                                   and not gate.waiting_puts
                                   and gate.awaiting_readback is None
                                   and (not gate.require_other_put or gate.other_put_confirmed))
                    stage = gate.stage if should_gate else None
                if stage == "unavailable":
                    event["status"] = 503
                    self.send_response(503)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if stage == "aborted":
                    event["aborted"] = True
                    self.close_connection = True
                    return
                if stage == "before":
                    gate.reached.set()
                    gate.release.wait()
                    if gate.aborted.is_set():
                        event["aborted"] = True
                        self.close_connection = True
                        return

                connection = HTTPConnection(gate.host, gate.port, timeout=60)
                try:
                    connection.putrequest(self.command, gate.prefix + self.path,
                                          skip_host=True, skip_accept_encoding=True)
                    for name, value in self.headers.items():
                        if name.lower() not in {"connection", "proxy-connection", "keep-alive",
                                                "transfer-encoding", "upgrade"}:
                            connection.putheader(name, value)
                    connection.endheaders(body)
                    response = connection.getresponse()
                    payload = response.read()
                    if gate.edit_body:
                        payload = gate.edit_body(self.path, payload)
                    event["finished"] = time.monotonic()
                    if counter is not None:
                        with gate.lock:
                            counter["sentBytes"] += len(payload)
                    event["status"] = response.status
                    if self.command == "PUT" and not gate.path_matches(self.path) and 200 <= response.status < 300:
                        with gate.lock:
                            gate.other_put_confirmed = True
                            if gate.waiting_puts and gate.waiting_puts[0] in self.path:
                                gate.waiting_puts.pop(0)
                    if 200 <= response.status < 300:
                        path = urlsplit(self.path).path
                        with gate.lock:
                            if gate.awaiting_readback and path.startswith(gate.awaiting_readback):
                                if self.command == "PUT":
                                    gate.uploaded_paths.add(path)
                                elif self.command == "GET" and path in gate.uploaded_paths:
                                    gate.awaiting_readback = None
                    if stage == "after" and 200 <= response.status < 300:
                        gate.reached.set()
                        gate.release.wait()
                        if gate.aborted.is_set():
                            event["response_dropped"] = True
                            self.close_connection = True
                            return
                    self.send_response(response.status, response.reason)
                    if stage == "before":
                        self.send_header("Connection", "close")
                    for name, value in response.getheaders():
                        if name.lower() not in {"connection", "transfer-encoding", "keep-alive"} and not (
                            name.lower() == "content-length" and self.command != "HEAD"
                        ):
                            self.send_header(name, value)
                    if self.command != "HEAD":
                        self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    with gate.lock:
                        cut = self.command == "GET" and gate.cut_next and gate.cut_next(self.path)
                        if cut:
                            gate.cut_next = None
                    if cut:
                        event["cut_at"] = len(payload) // 2
                        self.wfile.write(payload[:event["cut_at"]])
                        self.close_connection = True
                        return
                    if stage == "halfway":
                        half = len(payload) // 2
                        self.wfile.write(payload[:half])
                        gate.reached.set()
                        gate.release.wait()
                        payload = payload[half:]
                    if self.command != "HEAD":
                        self.wfile.write(payload)
                finally:
                    connection.close()

            def log_message(self, _format, *_args):
                return

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = Thread(target=self.server.serve_forever, daemon=True)

    @property
    def endpoint(self):
        return f"http://127.0.0.1:{self.server.server_port}"

    def start(self):
        self.thread.start()
        return self

    def record(self, event):
        self.events.append(event)

    def observe(self):
        with self.lock:
            return list(self.events)

    def arm(self, observed_path, stage, require_other_put=False, method="PUT", *,
            after_puts=(), after_readback=None):
        if stage not in {"before", "after", "halfway", "unavailable"}:
            raise ValueError("Invalid S3 gate stage.")
        with self.lock:
            self.path_matches = observed_path if callable(observed_path) else lambda path: path == observed_path
            self.method = method
            self.stage = stage
            self.require_other_put = require_other_put
            self.other_put_confirmed = False
            self.waiting_puts = list(after_puts)
            self.awaiting_readback = after_readback
            self.uploaded_paths.clear()
            self.reached.clear()
            self.release.clear()
            self.aborted.clear()

    def open(self):
        self.release.set()
        with self.lock:
            self.stage = None

    def abort(self):
        self.aborted.set()
        self.release.set()
        with self.lock:
            self.stage = "aborted"

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def __enter__(self):
        return self.start()

    def __exit__(self, *_exc):
        self.open()
        self.close()


class S3Meter(S3Gate):
    """Count requests and body bytes by phase without keeping the test objects."""

    def __init__(self, upstream):
        super().__init__(upstream)
        self.phase = "setup"
        self.stats = defaultdict(lambda: defaultdict(Counter))

    def boundary(self, phase):
        with self.lock:
            self.phase = phase

    def record(self, event):
        url = urlsplit(event["path"])
        key = url.path.strip("/").partition("/")[2] or parse_qs(url.query).get("prefix", [""])[0]
        group = key.split("/", 1)[0]
        target = {"files": "source", "copies": "s3", "copies-v3": "s3-v3"}.get(group, "bucket")
        counts = self.stats[self.phase][target]
        counts[event["method"]] += 1
        counts["receivedBytes"] += len(event["body"])
        return counts

    def totals(self):
        with self.lock:
            return {phase: sum(groups.values(), Counter()) for phase, groups in self.stats.items()}
