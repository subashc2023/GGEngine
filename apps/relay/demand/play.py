"""Launch one game with a temporary regional relay or a configured TLS fallback."""

import argparse
import contextlib
import getpass
import ipaddress
import json
import os
import re
import secrets
import signal
import socket
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import time
import warnings
from pathlib import Path


class Invalid(Exception):
    """A message safe to show without including the request, reply or invitation."""

    def __init__(self, message, code="unavailable"):
        super().__init__(message)
        self.code = code


class Arguments(argparse.ArgumentParser):
    def error(self, message):
        # argparse otherwise echoes a token or code entered by mistake.
        self.exit(2, "Check the launcher arguments. See --help for available options.\n")

    def invalid(self, message):
        self.exit(2, message + "\n")


def token(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise Invalid("Use a private host token file you own.")
        value = file.read(66)
        if not re.fullmatch(rb"[a-f0-9]{64}\n?", value):
            raise Invalid("Invalid host token file.")
        return value.strip().decode("ascii")


def request(path, region, secret):
    parent = path.parent.lstat()
    entry = path.lstat()
    if (
        not stat.S_ISDIR(parent.st_mode)
        or parent.st_mode & 0o077
        or not stat.S_ISSOCK(entry.st_mode)
        or parent.st_uid != os.getuid()
        or entry.st_uid != os.getuid()
    ):
        raise Invalid("Use a local socket in a private directory you own.")
    message = {"op": "lookup", "region": region}
    if secret:
        message.update(op="start", token=secret)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        deadline = time.monotonic() + 12
        stream.settimeout(12)
        stream.connect(str(path))
        stream.sendall(json.dumps(message).encode() + b"\n")
        data = bytearray()
        while b"\n" not in data:
            stream.settimeout(max(0, deadline - time.monotonic()))
            chunk = stream.recv(8192 - len(data))
            if not chunk:
                raise Invalid("Incomplete relay directory response.")
            data.extend(chunk)
    if not data.endswith(b"\n") or data.count(b"\n") != 1:
        raise Invalid("Expected one relay directory response.")
    reply = json.loads(data.decode("utf-8"))
    if isinstance(reply, dict) and set(reply) == {"error"} and isinstance(reply["error"], str):
        errors = {
            "offline": "offline",
            "denied": "denied",
            "launch limit": "limit",
            "retiring": "retiring",
        }
        raise Invalid(
            "The requested regional relay is unavailable.",
            errors.get(reply["error"], "unavailable"),
        )
    if (
        not isinstance(reply, dict)
        or set(reply) != {"region", "address", "cert"}
        or not all(isinstance(value, str) for value in reply.values())
        or reply["region"] != region
    ):
        raise Invalid("The requested regional relay is unavailable.")
    return reply["address"], reply["cert"]


def verify(address, cert, hosting=False):
    # Keep this local provider limited to canonical loopback IPs, even before DNS.
    match = re.fullmatch(r"tls://([0-9.]+):([1-9][0-9]{0,4})", address)
    if not match or int(match[2]) > 65535:
        raise Invalid("Expected a local TLS relay.")
    ip = ipaddress.IPv4Address(match[1])
    if not ip.is_loopback or str(ip) != match[1]:
        raise Invalid("Expected a loopback relay.")
    der = ssl.PEM_cert_to_DER_cert(cert)
    leaf = ssl.DER_cert_to_PEM_cert(der)
    if leaf.strip() != cert.strip():
        raise Invalid("Expected one PEM certificate.")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    context.load_verify_locations(cadata=leaf)
    context.set_alpn_protocols(["gg-relay/2"])
    tcp = socket.create_connection((str(ip), int(match[2])), timeout=3)
    with tcp, context.wrap_socket(tcp, server_hostname=str(ip)) as tls:
        if tls.selected_alpn_protocol() != "gg-relay/2" or tls.getpeercert(binary_form=True) != der:
            raise Invalid("The local relay identity did not match.")
        if hosting:
            # Hold a separate room's reconnect lease while the game starts. A warm
            # relay could otherwise finish its idle interval during the handoff.
            tls.sendall(f"gg-relay 2 host {secrets.token_hex(16)}\n".encode("ascii"))
            with tls.makefile("rb") as reader:
                if not re.fullmatch(rb"hosting [0-9a-f]{64}\n", reader.readline(80)):
                    raise Invalid("The relay is not accepting hosts.")
    return leaf


def relay(path, region, secret):
    if not ssl.HAS_TLSv1_3 or not ssl.HAS_ALPN:
        raise Invalid("Use Python with TLS 1.3 and ALPN.")
    address, cert = request(path, region, secret)
    return address, verify(address, cert, secret is not None)


def menu_request(conn, args, secret):
    # The invitation never leaves the game. Only these two lines can reach the broker.
    deadline = time.monotonic() + 1
    line = bytearray()
    while b"\n" not in line and len(line) < 16:
        conn.settimeout(max(0, deadline - time.monotonic()))
        chunk = conn.recv(16 - len(line))
        if not chunk:
            break
        line.extend(chunk)
    if line == f"join {args.region}\n".encode():
        secret = None
    elif not secret or line != f"host {args.region}\n".encode():
        return {"error": "denied"}
    address, leaf = relay(args.socket, args.region, secret)
    return {"region": args.region, "address": address, "cert": leaf}


def serve_menu(listener, stopped, args, secret):
    while not stopped.is_set():
        try:
            conn, _ = listener.accept()
        except socket.timeout:
            continue
        except OSError:
            return
        with conn, contextlib.suppress(OSError):
            try:
                result = menu_request(conn, args, secret)
            except Invalid as error:
                result = {"error": error.code}
            except (OSError, ValueError, RecursionError):
                result = {"error": "unavailable"}
            data = json.dumps(result).encode("ascii") + b"\n"
            conn.settimeout(1)
            conn.sendall(data if len(data) <= 8192 else b'{"error":"unavailable"}\n')


def menu(args, game, env):
    secret = token(args.token_file) if args.token_file else None
    # Use a short absolute name for Darwin's 104-byte Unix socket path limit.
    with (
        tempfile.TemporaryDirectory(dir="/tmp") as folder,
        socket.socket(socket.AF_UNIX) as listener,
    ):
        path = str(Path(folder) / "menu.sock")
        listener.bind(path)
        listener.listen(4)
        listener.settimeout(0.1)
        env.update(GG_RELAY_MENU=path, GG_RELAY_REGION=args.region)
        if secret:
            env["GG_RELAY_HOST"] = "1"
        # Game exit must still close the socket while a broker call is outstanding.
        stopped = threading.Event()
        worker = threading.Thread(
            target=serve_menu, args=(listener, stopped, args, secret), daemon=True
        )
        worker.start()
        try:
            return subprocess.run(game, env=env, check=False).returncode
        finally:
            stopped.set()
            worker.join(timeout=0.2)


def invitation():
    code = os.environ.get("GG_CODE")
    if code is None:
        # Refuse getpass's fallback to echoed input on a pipe.
        with warnings.catch_warnings():
            warnings.simplefilter("error", getpass.GetPassWarning)
            code = getpass.getpass("Invitation: ")
    tag, _, body = code.strip().partition(":")
    if not re.fullmatch("[A-Za-z]{1,3}", tag) or not re.fullmatch(
        "[0-9A-TV-Za-tv-z]{12}", body.replace("-", "").replace(" ", "")
    ):
        raise Invalid("Enter the region and all 12 invitation symbols.")
    return tag.upper(), code.strip()


def roots(path):
    # SSL_CERT_FILE replaces native trust. Add fallback roots only for a mixed list.
    if path is None:
        default = ssl.get_default_verify_paths().openssl_cafile
        files = (default, "/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt")
        path = next((Path(p) for p in files if p and Path(p).is_file()), None)
    if path is None:
        raise Invalid("Specify --fallback-ca with a trusted PEM bundle.")
    # Never copy a private key or other text from a combined PEM into the game.
    source = path.read_text(encoding="ascii")
    certificates = re.findall(
        r"-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----", source
    )
    bundle = "\n".join(certificates) + "\n"
    ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT).load_verify_locations(cadata=bundle)
    return bundle


def play(args, game):
    # Only the game sees a guest's invitation. It gets no operator credentials.
    keep = (
        "HOME",
        "PATH",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "USER",
        "NO_COLOR",
        "RUST_LOG",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XAUTHORITY",
        "VK_ICD_FILENAMES",
        "VK_DRIVER_FILES",
        "VK_ADD_LAYER_PATH",
        "VULKAN_SDK",
        "SLANGC",
    )
    env = {key: os.environ[key] for key in keep if key in os.environ}
    if args.mode == "menu":
        return menu(args, game, env)
    routes = []
    bundle = ""
    host = args.mode == "host"
    selected = args.region
    if not host:
        selected, env["GG_CODE"] = invitation()
    if selected == args.region:
        secret = token(args.token_file) if host else None
        try:
            address, bundle = relay(args.socket, selected, secret)
            routes.append(f"{selected}={address}")
        except (Invalid, OSError, ValueError, RecursionError) as error:
            if not host or not args.fallback:
                if isinstance(error, Invalid):
                    raise
                raise Invalid("Could not verify the local relay.") from None
            print("Local relay unavailable. Using the configured fallback.", file=sys.stderr)
    if args.fallback and (host or selected == args.fallback.split("=")[0].upper()):
        routes.append(args.fallback)
        if bundle or args.fallback_ca:
            bundle += roots(args.fallback_ca)
    if not routes:
        raise Invalid("Unknown invitation region.")
    session = ["--host", "--invite"] if host else ["--join"]
    command = [game[0], *session, "--relays", ",".join(routes), *game[1:]]
    with tempfile.TemporaryDirectory() as directory:
        if bundle:
            path = Path(directory) / "trust.pem"
            path.write_text(bundle, encoding="ascii")
            env["SSL_CERT_FILE"] = str(path)
        return subprocess.run(command, env=env, check=False).returncode


def main(argv):
    parser = Arguments(
        description=__doc__, allow_abbrev=False, epilog="End with -- GAME [GAME_ARGS ...]."
    )
    parser.add_argument("mode", choices=["host", "join", "menu"])
    parser.add_argument("--socket", type=Path, required=True)
    parser.add_argument(
        "--token-file", type=Path, help="Required for host, enables hosting in menu"
    )
    parser.add_argument("--region", default="OH")
    parser.add_argument("--fallback", metavar="PR=tls://host:port")
    parser.add_argument("--fallback-ca", type=Path, help="PEM trust bundle for the fallback")
    index = argv.index("--") if "--" in argv else len(argv)
    args = parser.parse_args(argv[:index])
    game = argv[index + 1 :]
    reserved = {
        "--relay",
        "--relays",
        "--relay-host-key",
        "--relay-host-cert",
        "--key",
        "--code",
        "--host",
        "--join",
        "--invite",
        "--serve",
        "--connect",
    }
    if args.mode == "menu":
        if args.fallback is not None or args.fallback_ca:
            parser.invalid("The game menu uses only the local relay directory.")
        reserved.update(["--rollback", "--link", "--record", "--replay"])
    elif (args.mode == "host") != bool(args.token_file):
        parser.invalid("Host needs --token-file. Join takes no token.")
    if not game or any(arg.split("=")[0] in reserved for arg in game[1:]):
        parser.invalid("Give -- GAME [GAME_ARGS ...] without session flags.")
    if not re.fullmatch("[A-Za-z]{1,3}", args.region):
        parser.invalid("Use one to three letters for --region.")
    args.region = args.region.upper()
    if args.fallback is not None:
        relay = re.fullmatch(
            r"([A-Za-z]{1,3})=tls://[A-Za-z0-9.-]+:([1-9][0-9]{0,4})", args.fallback
        )
        if not relay or relay[1].upper() == args.region or int(relay[2]) > 65535:
            parser.invalid("Use a distinct TLS fallback such as PR=tls://host:7801.")
    elif args.fallback_ca:
        parser.invalid("--fallback-ca requires --fallback.")
    try:
        return play(args, game)
    except Invalid as error:
        sys.exit(str(error))
    except (OSError, ValueError, EOFError, getpass.GetPassWarning):
        sys.exit("Check the game, relay directory, trust files and invitation input.")


if __name__ == "__main__":
    os.umask(0o077)
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
