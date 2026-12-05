import contextlib
import imaplib
import json
import os
import re
import ssl
import sys
import unicodedata
from email import policy
from email.errors import MessageError
from email.message import EmailMessage
from email.parser import BytesParser
from pathlib import Path


MAX_UID = 2**32 - 1
MAX_MESSAGES = 4
MAX_ATTACHMENTS = 64
CONTROL_BYTES = 2 * 1024 * 1024
MIME_POLICY = policy.default.clone(raise_on_defect=True)


class PollError(Exception):
    pass


class BoundedImap(imaplib.IMAP4_SSL):
    def __init__(self, host, port, context):
        self.remaining = CONTROL_BYTES
        super().__init__(host, port, ssl_context=context, timeout=15)

    def read(self, size):
        if size > self.remaining:
            raise PollError("transport")
        self.remaining -= size
        data = super().read(size)
        if len(data) != size:
            raise PollError("transport")
        return data

    def readline(self):
        line = super().readline()
        self.remaining -= len(line)
        if self.remaining < 0:
            raise PollError("transport")
        return line


def quoted(value):
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def response_data(reply):
    status, data = reply
    if status != "OK":
        raise PollError("transport")
    return data


def uid_number(data):
    if not isinstance(data, bytes) or not re.fullmatch(rb"[1-9][0-9]{0,9}", data):
        raise PollError("transport")
    value = int(data)
    if value > MAX_UID:
        raise PollError("transport")
    return value


def search_uids(client, after):
    if after == MAX_UID:
        return []
    client.remaining = CONTROL_BYTES
    data = response_data(client.uid("SEARCH", None, "UID", f"{after + 1}:{MAX_UID}"))
    if len(data) != 1 or not isinstance(data[0], bytes):
        raise PollError("transport")
    values = {uid_number(token) for token in data[0].split()}
    if any(uid <= after for uid in values):
        raise PollError("transport")
    return sorted(values)[:MAX_MESSAGES]


def fetch_message(client, uid, limit):
    client.remaining = CONTROL_BYTES + limit + 1
    data = response_data(
        client.uid("FETCH", str(uid), f"(UID RFC822.SIZE BODY.PEEK[]<0.{limit + 1}>)")
    )
    bodies = [
        (index, item) for index, item in enumerate(data) if isinstance(item, tuple)
    ]
    if not bodies:
        if data == [None]:
            raise PollError("missing")
        raise PollError("transport")
    if len(bodies) != 1:
        raise PollError("transport")
    index, (prefix, body) = bodies[0]
    if not re.search(rb"[ (]BODY\[\](?:<0>)? \{[0-9]+\}$", prefix, re.IGNORECASE):
        raise PollError("transport")
    if index + 1 >= len(data) or not isinstance(data[index + 1], bytes):
        raise PollError("transport")
    metadata = prefix + b" " + data[index + 1]
    received_uid = re.search(rb"\bUID ([1-9][0-9]{0,9})\b", metadata, re.IGNORECASE)
    size = re.search(rb"\bRFC822\.SIZE ([0-9]{1,10})\b", metadata, re.IGNORECASE)
    if not received_uid or uid_number(received_uid[1]) != uid or not size:
        raise PollError("transport")
    if len(body) > limit or int(size[1]) > limit:
        raise PollError("messageLimit")
    if not body or len(body) != int(size[1]):
        raise PollError("transport")
    return body


def filename(part):
    name = part.get_filename()
    if name:
        name = name.replace("\\", "/").rsplit("/", 1)[-1]
        name = "".join(char for char in name if unicodedata.category(char)[0] != "C")
        name = name.encode("utf-8")[:180].decode("utf-8", "ignore").strip()
        if name not in ("", ".", ".."):
            return name
    if part.get_content_type() == "message/rfc822":
        return "attachment.eml"
    return "attachment"


def classify_parts(part):
    for field in ("Content-Type", "Content-Disposition", "Content-Transfer-Encoding"):
        headers = part.get_all(field, [])
        if len(headers) > 1 or any(header.defects for header in headers):
            raise PollError("mime")
    if (
        part.get_content_disposition() == "attachment"
        or part.get_filename() is not None
        or part.get_content_type() == "message/rfc822"
    ):
        yield "attachment", part
    elif part.get_content_maintype() == "multipart":
        for child in part.iter_parts():
            yield from classify_parts(child)
    elif part.get_content_type() in ("text/plain", "text/html"):
        yield part.get_content_subtype(), part


def attachment_bytes(part):
    encoding = str(part.get("Content-Transfer-Encoding", "7bit")).strip().lower()
    if encoding not in ("7bit", "8bit", "binary", "base64", "quoted-printable"):
        raise PollError("mime")
    if part.is_multipart():
        if encoding in ("base64", "quoted-printable"):
            raise PollError("mime")
        output_policy = policy.SMTP.clone(refold_source="none")
        if part.get_content_type() == "message/rfc822":
            (embedded,) = part.get_payload()
            return embedded.as_bytes(policy=output_policy)
        return part.as_bytes(policy=output_policy)
    return part.get_payload(decode=True)


def stage_message(
    raw, uid, directory, file_limit, message_limit, attachment_limit=MAX_ATTACHMENTS,
    mime_parts_limit=None, include_event=False,
):
    def make_part(policy):
        nonlocal part_count
        part_count += 1
        if mime_parts_limit is not None and part_count > mime_parts_limit:
            raise PollError("attachmentLimit")
        return EmailMessage(policy=policy)

    part_count = 0
    attachments = []
    bodies = {}
    total = 0
    try:
        message = BytesParser(_class=make_part, policy=MIME_POLICY).parsebytes(raw)
        for kind, part in classify_parts(message):
            if kind != "attachment":
                bodies.setdefault(kind, part)
                continue
            index = len(attachments) + 1
            if index > attachment_limit:
                raise PollError("attachmentLimit")
            data = attachment_bytes(part)
            total += len(data)
            if not data or len(data) > file_limit or total > message_limit:
                raise PollError("attachmentLimit")
            with (directory / f"{uid}.{index}").open("xb") as staged:
                staged.write(data)
            attachments.append({
                "name": filename(part),
                "contentType": part.get_content_type(),
                "size": len(data),
            })
        result = {"uid": uid, "attachments": attachments}
        if include_event:
            headers = {}
            for name, value in message.items():
                headers.setdefault(name.lower(), []).append(str(value))
            result["email"] = {
                "messageId": str(message["Message-ID"]) if message["Message-ID"] is not None else None,
                "subject": str(message["Subject"]) if message["Subject"] is not None else "",
                "headers": headers,
                "text": event_body(bodies.get("plain")),
                "html": event_body(bodies.get("html")),
            }
            if len(json.dumps(result, ensure_ascii=False).encode("utf-8")) > 256 * 1024:
                raise PollError("messageLimit")
    except (MessageError, ValueError, UnicodeError, LookupError, RecursionError) as error:
        raise PollError("mime") from error
    return result


def event_body(body):
    if body is None:
        return None
    charset = body.get_content_charset() or "utf-8"
    return body.get_payload(decode=True).decode(charset, errors="replace")


def poll(request, directory, context):
    result = {"epoch": None, "messages": [], "failure": None}
    client = None
    uid = None
    try:
        client = BoundedImap(request["host"], request["port"], context)
        client.remaining = CONTROL_BYTES
        client.login(quoted(request["username"]), request["password"])
        client.remaining = CONTROL_BYTES
        response_data(client.select(quoted(request["mailbox"]), readonly=True))
        _, values = client.response("UIDVALIDITY")
        (value,) = values
        epoch = uid_number(value)
        result["epoch"] = epoch
        after = request["after"] if request["epoch"] == epoch else 0
        for uid in search_uids(client, after):
            raw = fetch_message(client, uid, request["maxMessageBytes"])
            message = stage_message(
                raw, uid, directory, request["maxFileBytes"], request["maxMessageBytes"]
            )
            result["messages"].append(message)
    except PollError as error:
        result["failure"] = {"kind": str(error), "uid": uid}
    except (imaplib.IMAP4.error, OSError, ValueError, EOFError):
        result["failure"] = {"kind": "transport", "uid": uid}
    finally:
        if client is not None:
            with contextlib.suppress(OSError):
                client.shutdown()
    return result


if __name__ == "__main__":
    os.umask(0o077)
    if sys.argv[1:] and sys.argv[1] in ("--message", "--email-event"):
        file_limit, message_limit, attachment_limit = map(int, sys.argv[2:])
        raw = sys.stdin.buffer.read(message_limit + 1)
        if not raw or len(raw) > message_limit:
            raise SystemExit(1)
        try:
            result = stage_message(
                raw, 1, Path.cwd(), file_limit, message_limit, attachment_limit, 128,
                include_event=sys.argv[1] == "--email-event",
            )
        except PollError:
            result = {"attachments": None}
        print(json.dumps(result))
    else:
        request = json.load(sys.stdin)
        print(json.dumps(poll(request, Path.cwd(), ssl.create_default_context())))
