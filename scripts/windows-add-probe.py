#!/usr/bin/env python3
"""Replay the exact request Windows sends when it adds a scanner, to two daemons.

Run on the box through `scripts/deploy.sh probe`, or from any machine on the LAN:
`python3 scripts/windows-add-probe.py 8090 8091 192.168.1.100`.

Captured from the wire (192.168.1.36 -> :8090) during the one add that worked:

    GET /eSCL/ScannerCapabilities HTTP/1.1
    Connection: Close
    User-Agent: Escl Scan Client
    Host: 192.168.1.100:8090

Nothing else. One request, one connection, and the answer decides whether the
device can be added — so this asks for that byte string and no other, and prints
what came back. Windows' header order is preserved because a daemon that matches on
the request rather than answers it is the thing being looked for.
"""
import socket
import sys

CPP = int(sys.argv[1]) if len(sys.argv) > 1 else 8090
RUST = int(sys.argv[2]) if len(sys.argv) > 2 else 8091
HOST = sys.argv[3] if len(sys.argv) > 3 else "192.168.1.100"

BLOB = (
    "GET /eSCL/ScannerCapabilities HTTP/1.1\r\n"
    "Connection: Close\r\n"
    "User-Agent: Escl Scan Client\r\n"
    "Host: {host}:{port}\r\n"
    "\r\n"
)


def ask(port):
    try:
        s = socket.create_connection((HOST, port), timeout=15)
    except OSError as e:
        return "CONNECT FAILED %s" % e
    s.settimeout(15)
    out = b""
    try:
        s.sendall(BLOB.format(host=HOST, port=port).encode("latin1"))
        while True:
            try:
                chunk = s.recv(8192)
            except socket.timeout:
                out += b"<timed out>"
                break
            except OSError as e:
                out += ("<recv error %s>" % e).encode()
                break
            if not chunk:
                break
            out += chunk
    finally:
        s.close()
    head, _, body = out.partition(b"\r\n\r\n")
    lines = [l for l in head.decode("latin1").split("\r\n") if l]
    uuid = ""
    for marker in (b"<pwg:UUID>", b"<scan:UUID>"):
        at = body.find(marker)
        if at >= 0:
            uuid = body[at + len(marker):body.find(b"<", at + len(marker))].decode("latin1")
            break
    return "HTTP=%s | body=%d bytes | MakeAndModel=%s | UUID=%s | closed=%s" % (
        lines[0] if lines else "(nothing)",
        len(body),
        (body.split(b"<pwg:MakeAndModel>")[1].split(b"<")[0].decode("latin1")
         if b"<pwg:MakeAndModel>" in body else "-"),
        uuid or "-",
        out.endswith(b"<timed out>") is False,
    )


for label, port in (("cpp  :%d" % CPP, CPP), ("rust :%d" % RUST, RUST)):
    try:
        print("%s -> %s" % (label, ask(port)), flush=True)
    except Exception as e:
        print("%s -> PROBE BROKE %r" % (label, e), flush=True)
