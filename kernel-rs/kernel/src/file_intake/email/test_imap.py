import contextlib
import json
import re
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

from imap import PollError, poll, stage_message


FIXTURE = Path(__file__).with_name("mixed.eml").read_bytes().replace(b"\n", b"\r\n")


class EmailMetadataTests(unittest.TestCase):
    def test_named_inline_parts_are_never_message_bodies(self):
        raw = (
            b"Subject: Fixture\r\nContent-Type: multipart/mixed; boundary=test\r\n\r\n"
            b"--test\r\nContent-Type: text/plain\r\n"
            b"Content-Disposition: inline; filename=private.txt\r\n\r\nPrivate text\r\n"
            b"--test\r\nContent-Type: text/html\r\n"
            b"Content-Disposition: inline; filename=private.html\r\n\r\n<p>Private</p>\r\n"
            b"--test--\r\n"
        )
        with tempfile.TemporaryDirectory() as directory:
            result = stage_message(raw, 1, Path(directory), 1024, 4096, include_event=True)
            self.assertIsNone(result["email"]["text"])
            self.assertIsNone(result["email"]["html"])
            self.assertEqual(len(result["attachments"]), 2)
            self.assertEqual((Path(directory) / "1.1").read_bytes(), b"Private text")


class FixtureImap(socketserver.StreamRequestHandler):
    def handle(self):
        self.wfile.write(b"* OK IMAP fixture ready\r\n")
        for line in self.rfile:
            tag, command = line.strip().split(b" ", 1)
            self.server.commands.append(command)
            if command == b"CAPABILITY":
                response = b"* CAPABILITY IMAP4rev1\r\n"
            elif command == b'LOGIN "fixture user" "fixture-password"':
                response = b""
            elif command == b'EXAMINE "intake folder"':
                response = (
                    b"* FLAGS (\\Seen)\r\n"
                    b"* 5 EXISTS\r\n"
                    b"* 0 RECENT\r\n"
                    + f"* OK [UIDVALIDITY {self.server.epoch}] Valid UIDs\r\n".encode()
                )
            elif search := re.fullmatch(rb"UID SEARCH UID ([0-9]+):4294967295", command):
                uids = (str(uid).encode() for uid in (901, 42, 100) if uid >= int(search[1]))
                response = b"* SEARCH " + b" ".join(uids) + b"\r\n"
            elif fetch := re.fullmatch(
                rb"UID FETCH ([0-9]+) \(UID RFC822.SIZE BODY.PEEK\[\]<0\.([0-9]+)>\)",
                command,
            ):
                if int(fetch[1]) == self.server.missing:
                    response = b""
                else:
                    body = FIXTURE[: int(fetch[2])]
                    response = (
                        f"* 2 FETCH (BODY[]<0> {{{len(body)}}}\r\n".encode()
                        + body
                        + b" UID " + fetch[1]
                        + f" RFC822.SIZE {len(FIXTURE)})\r\n".encode()
                    )
            else:
                self.wfile.write(tag + b" BAD Unexpected fixture command\r\n")
                continue
            self.wfile.write(response + tag + b" OK complete\r\n")


class LocalImapServer(socketserver.TCPServer):
    def __init__(self, context, epoch, missing):
        self.context = context
        self.epoch = epoch
        self.missing = missing
        self.commands = []
        super().__init__(("127.0.0.1", 0), FixtureImap)

    def get_request(self):
        connection, address = super().get_request()
        try:
            connection.settimeout(3)
            return self.context.wrap_socket(connection, server_side=True), address
        except OSError:
            connection.close()
            raise


class EmailIntakeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        directory = Path(temp.name)
        cert, key = directory / "cert.pem", directory / "key.pem"
        subprocess.run(
            [
                "openssl", "req", "-x509", "-nodes", "-newkey", "rsa:2048",
                "-days", "1", "-subj", "/CN=localhost",
                "-addext", "subjectAltName=DNS:localhost",
                "-out", str(cert), "-keyout", str(key),
            ],
            check=True,
            capture_output=True,
        )
        cls.server_context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        cls.server_context.load_cert_chain(cert, key)
        cls.client_context = ssl.create_default_context(cafile=str(cert))
        cls.cert = cert

    @contextlib.contextmanager
    def server(self, epoch=101, missing=None):
        with LocalImapServer(self.server_context, epoch, missing) as server:
            thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01})
            thread.start()
            try:
                yield server
            finally:
                server.shutdown()
                thread.join()

    def query(self, server, directory, *, after=0, epoch=None, limit=4096,
              host="localhost", context=None):
        return poll(
            {
                "host": host, "port": server.server_address[1],
                "username": "fixture user", "password": "fixture-password",
                "mailbox": "intake folder", "epoch": epoch, "after": after,
                "maxMessageBytes": limit, "maxFileBytes": 1024,
            },
            directory,
            context or self.client_context,
        )

    def test_tls_read_only_uid_resume_and_generation_change(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            with self.server() as server:
                result = self.query(server, root, after=42, epoch=101)
                self.assertEqual(result["epoch"], 101)
                self.assertIsNone(result["failure"])
                self.assertEqual([msg["uid"] for msg in result["messages"]], [100, 901])
                self.assertIn(b'EXAMINE "intake folder"', server.commands)
                self.assertIn(b"UID SEARCH UID 43:4294967295", server.commands)
                self.assertNotIn(b"UID FETCH 42", b" ".join(server.commands))
            fresh = root / "new-epoch"
            fresh.mkdir()
            with self.server(epoch=102) as server:
                result = self.query(server, fresh, after=901, epoch=101)
                self.assertIsNone(result["failure"])
                self.assertEqual([msg["uid"] for msg in result["messages"]], [42, 100, 901])
                self.assertIn(b"UID SEARCH UID 1:4294967295", server.commands)

    def test_tls_rejects_an_untrusted_certificate_or_wrong_host(self):
        with tempfile.TemporaryDirectory() as root, self.server() as server:
            for kwargs in (
                {"context": ssl.create_default_context()},
                {"host": "127.0.0.1"},
            ):
                result = self.query(server, Path(root), **kwargs)
                self.assertEqual(result["failure"], {"kind": "transport", "uid": None})
            self.assertEqual(server.commands, [])

    def test_helper_reads_credentials_from_stdin_and_stages_the_batch(self):
        helper = Path(__file__).with_name("imap.py").read_text()
        trust_fixture = (
            "import functools, ssl\n"
            "ssl.create_default_context = functools.partial("
            f"ssl.create_default_context, cafile={str(self.cert)!r})\n"
        )
        with tempfile.TemporaryDirectory() as root, self.server() as server:
            request = {
                "host": "localhost", "port": server.server_address[1],
                "username": "fixture user", "password": "fixture-password",
                "mailbox": "intake folder", "epoch": 101, "after": 100,
                "maxMessageBytes": 4096, "maxFileBytes": 1024,
            }
            result = subprocess.run(
                [sys.executable, "-I", "-B", "-c", trust_fixture + helper],
                input=json.dumps(request), text=True, capture_output=True,
                cwd=root, timeout=5, check=True,
            )
            batch = json.loads(result.stdout)
            self.assertIsNone(batch["failure"])
            self.assertEqual([msg["uid"] for msg in batch["messages"]], [901])
            self.assertEqual((Path(root) / "901.1").read_bytes(), b"\x00\x01\x02\x03\xff")

    def test_partial_fetch_stops_on_oversize_or_disappearance(self):
        with tempfile.TemporaryDirectory() as root, self.server() as server:
            result = self.query(server, Path(root), limit=128)
            self.assertEqual(result["messages"], [])
            self.assertEqual(result["failure"], {"kind": "messageLimit", "uid": 42})
            self.assertIn(b"UID FETCH 42 (UID RFC822.SIZE BODY.PEEK[]<0.129>)", server.commands)
            self.assertEqual(list(Path(root).iterdir()), [])
        with tempfile.TemporaryDirectory() as root, self.server(missing=100) as server:
            result = self.query(server, Path(root))
            self.assertEqual([msg["uid"] for msg in result["messages"]], [42])
            self.assertEqual(result["failure"], {"kind": "missing", "uid": 100})

    def test_nested_mime_bytes_and_safe_filenames(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            result = stage_message(FIXTURE, 42, root, 1024, 4096)
            self.assertEqual([part["name"] for part in result["attachments"]],
                             ["sample.bin", "café.txt", "forwarded.eml"])
            self.assertEqual((root / "42.1").read_bytes(), b"\x00\x01\x02\x03\xff")
            self.assertEqual((root / "42.2").read_bytes(), "café".encode())
            self.assertIn(b"Subject: Forwarded fixture\r\n", (root / "42.3").read_bytes())

    def test_refuses_bad_mime_and_bounded_attachments(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            invalid = FIXTURE.replace(b"AAECA/8=", b"!not-base64!")
            with self.assertRaisesRegex(PollError, "^mime$"):
                stage_message(invalid, 42, root, 1024, 4096)
            invalid_type = FIXTURE.replace(b'multipart/mixed;', b'multipart mixed;')
            with self.assertRaisesRegex(PollError, "^mime$"):
                stage_message(invalid_type, 42, root, 1024, 4096)
            with self.assertRaisesRegex(PollError, "^attachmentLimit$"):
                stage_message(FIXTURE, 42, root, 4, 4096)
            empty = FIXTURE.replace(b"AAECA/8=", b"")
            with self.assertRaisesRegex(PollError, "^attachmentLimit$"):
                stage_message(empty, 42, root, 1024, 4096)
            excess = (
                b'Content-Type: multipart/mixed; boundary="n"\r\n\r\n'
                + b"--n\r\nContent-Disposition: attachment\r\n\r\nx\r\n" * 65
                + b"--n--\r\n"
            )
            with self.assertRaisesRegex(PollError, "^attachmentLimit$"):
                stage_message(excess, 42, root, 1024, 4096)


if __name__ == "__main__":
    unittest.main()
