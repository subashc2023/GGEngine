"""Supervise one loopback relay until idle, controller loss or the hard deadline."""

import json
import os
import select
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HOST = "127.0.0.1"


def identity(openssl, cert, key):
    subprocess.run(
        [
            openssl,
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-days",
            "1",
            "-subj",
            f"/CN={HOST}",
            "-addext",
            f"subjectAltName=IP:{HOST}",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "keyUsage=critical,digitalSignature",
            "-addext",
            "extendedKeyUsage=serverAuth",
            "-out",
            cert,
            "-keyout",
            key,
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        check=True,
        timeout=3,
    )


def ready(process, port, pem, until):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    context.load_verify_locations(cadata=pem)
    context.set_alpn_protocols(["gg-relay/2"])
    while time.monotonic() < until and process.poll() is None:
        try:
            raw = socket.create_connection((HOST, port), timeout=0.5)
        except ConnectionRefusedError:
            time.sleep(0.025)
            continue
        with raw, context.wrap_socket(raw, server_hostname=HOST) as peer:
            expected = ssl.PEM_cert_to_DER_cert(pem)
            return peer.selected_alpn_protocol() == "gg-relay/2" and peer.getpeercert(True) == expected
    return False


def supervise(relay, openssl, idle, deadline):
    with tempfile.TemporaryDirectory(dir=".") as folder:
        cert, key = Path(folder) / "leaf.pem", Path(folder) / "key.pem"
        identity(openssl, cert, key)
        pem = cert.read_text()
        with socket.socket() as candidate:
            candidate.bind((HOST, 0))
            port = candidate.getsockname()[1]
        process = subprocess.Popen(
            [
                relay,
                "--listen",
                f"{HOST}:{port}",
                "--host-ip",
                HOST,
                "--journal",
                "--idle-exit",
                idle,
                "--tls-cert",
                cert,
                "--tls-key",
                key,
            ],
            stdin=subprocess.DEVNULL,
            stdout=sys.stderr,
        )
        try:
            if not ready(process, port, pem, min(deadline, time.monotonic() + 3)):
                raise ValueError("relay unavailable")
            print(json.dumps({"address": f"tls://{HOST}:{port}", "cert": pem}), flush=True)
            while process.poll() is None:
                left = deadline - time.monotonic()
                if left <= 0 or select.select([sys.stdin], [], [], min(left, 0.2))[0]:
                    break
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


if __name__ == "__main__":
    os.umask(0o077)
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        # The monotonic clock on older macOS Python can have a process-local origin.
        supervise(*sys.argv[1:4], time.monotonic() + int(sys.argv[4]))
    except KeyboardInterrupt:
        sys.exit(1)
    except (ValueError, OSError, subprocess.SubprocessError):
        sys.exit("loopback relay failed to start")
