"""Exercise the installed listener with Python's FTP and explicit FTPS clients."""
import ftplib
import io
import json
import socket
import ssl
import sys

settings = json.load(sys.stdin)
port = settings["port"]
a, b = settings["a"], settings["b"]


def refused(client, command, code):
    try:
        client.sendcmd(command)
    except ftplib.error_perm as error:
        assert str(error).startswith(str(code)), str(error)
        return str(error)
    raise AssertionError("Command unexpectedly accepted: " + command.split()[0])


def connect(tls=False):
    if tls:
        context = ssl.create_default_context(cafile=settings["certificate"])
        client = ftplib.FTP_TLS(context=context, timeout=5)
    else:
        client = ftplib.FTP(timeout=5)
    client.connect("127.0.0.1", port)
    return client


def upload(client, name):
    assert client.storbinary("STOR " + name, io.BytesIO(b"fixture bytes")).startswith("226")


with connect() as client:
    assert "AUTH TLS" not in client.sendcmd("FEAT") or settings["tls"]
    if not settings["tls"]:
        refused(client, "AUTH TLS", 502)
    client.login(a["username"], a["password"])
    upload(client, "plain.txt")

with connect() as client:
    assert client.sendcmd("USER " + a["username"]).startswith("331")
    assert "TLS" in refused(client, "USER " + b["username"], 530)
    refused(client, "PASS " + a["password"], 503)
    refused(client, "USER legacy", 530)
    refused(client, "USER missing", 530)
    # Replacing the app segment cannot move a credential into another app.
    forged = a["username"].split(".")
    forged[1] = b["username"].split(".")[1]
    refused(client, "USER " + ".".join(forged), 530)

if settings["tls"]:
    with connect(True) as client:
        client.login(b["username"], b["password"])
        for command in ["PASV", "EPSV", "STOR clear.txt", "LIST", "RETR clear.txt"]:
            refused(client, command, 534)
        client.voidcmd("PBSZ 0")
        refused(client, "PROT C", 534)
        client.prot_p()
        for passive in ["PASV", "EPSV"]:
            client.sendcmd(passive)
            refused(client, "PROT C", 534)
        upload(client, "secure.txt")
        # A plain TCP stream on a private data port cannot produce a receipt.
        host, data_port = client.makepasv()
        data = socket.create_connection((host, data_port), timeout=5)
        client.sendcmd("STOR forged-clear.txt")
        data.sendall(b"not a TLS record\r\n")
        data.close()
        try:
            client.voidresp()
        except ftplib.error_temp as error:
            assert str(error).startswith("425"), str(error)
        else:
            raise AssertionError("Unencrypted data was accepted under PROT P")
    with connect(True) as client:
        client.auth()
        client.voidcmd("PBSZ 0")
        client.prot_c()
        client.login(b["username"], b["password"])
        refused(client, "EPSV", 534)
        client.prot_p()
        upload(client, "secure-after-login.txt")
    with connect(True) as client:
        client.login("legacy", "fixture only")
        refused(client, "EPSV", 534)
        client.voidcmd("PBSZ 0")
        refused(client, "PROT C", 534)
    with connect(True) as client:
        client.login(a["username"], a["password"])
        client.prot_p()
        upload(client, "optional-secure.txt")

print("FTP / FTPS transport checks passed")
