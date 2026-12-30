#!/usr/bin/env python3
"""Disposable local setup, pairing and relay acceptance. No real devices or accounts."""
from contextlib import ExitStack
from http.client import HTTPConnection
from pathlib import Path
from urllib.parse import parse_qs, urlsplit
import json
import os
import socket
import subprocess
import sys
import tempfile
import time

CLI = [sys.argv[1], "shared"]
BIN = sys.argv[1]


class SetupConnection(HTTPConnection):
    """Send a small JSON probe in one write, including its headers.

    The server can reject Host or Origin before reading a body. With
    http.client's separate writes, Windows can abort the connection as
    the second write arrives, losing the 403 we need to verify.
    """

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.pending = bytearray()

    def send(self, data):
        self.pending.extend(data)

    def getresponse(self):
        super().send(self.pending)
        self.pending.clear()
        return super().getresponse()


def run(*args):
    return subprocess.check_output(CLI + list(args), text=True).strip()


def start(stack, *args, env=None):
    process = stack.enter_context(
        subprocess.Popen(CLI + list(args), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
    )
    stack.callback(process.terminate)
    return process


def setup(stack, role, path):
    process = start(stack, "setup-" + role, path)
    url = urlsplit(next(line.strip() for line in process.stdout if line.startswith("http://")))
    assert url.hostname == "127.0.0.1"
    secret = url.fragment

    def post(op, status=200, request_origin=None, host=None, **data):
        http = SetupConnection(url.netloc, timeout=10)
        headers = {"Host": host or url.netloc, "Content-Type": "application/json",
                   "Origin": request_origin or "http://" + url.netloc, "X-Setup": secret}
        http.request("POST", "/setup", json.dumps(dict(op=op, **data)), headers)
        response = http.getresponse()
        body = response.read()
        http.close()
        assert response.status == status, (op, response.status, body[:160] if response.status == 400 else "")
        return json.loads(body) if status == 200 else None

    post("claim", 403, request_origin="https://example.test")
    post("claim", 403, host="example.test")
    session = post("claim")
    assert session["role"] == role
    if os.name == "nt":
        assert session["platform"] == "windows"
    post("claim", 403)
    post("info", 403)
    secret = session["token"]
    post("claim", 403)
    post.process = process
    return post


def check_up(root, stack):
    import re
    state, files = root / "agent", root / "projects"
    files.mkdir()
    env = dict(os.environ, SYMBIOTE_NEXUS_ORIGIN="https://127.0.0.1:1")

    def launch():
        proc = stack.enter_context(
            subprocess.Popen([BIN, "up", state, "--root", files], stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, text=True, env=env)
        )
        stack.callback(proc.terminate)
        lines = []
        for _ in range(4):
            line = proc.stdout.readline()
            assert line, "symbioted up exited early"
            lines.append(line.strip())
            if "Waiting for Nexus registration" in line:
                break
        return proc, lines

    proc, lines = launch()
    assert lines[0].startswith("Symbiote agent started"), lines
    url_line = next(line for line in lines if line.startswith("https://127.0.0.1:1/#connect=gateway."))
    match = re.fullmatch(r"https://127\.0\.0\.1:1/#connect=gateway\.([A-Za-z0-9_-]+)\.([0-9a-f]{64})", url_line)
    assert match, url_line
    cert1, claim1 = match.groups()
    cfg = json.loads((state / "gateway.json").read_text())
    assert cfg["network"] == "nexus" and cfg["browser_providers"] is True
    proc.terminate()
    proc.wait(timeout=10)
    proc2, lines2 = launch()
    url_line2 = next(line for line in lines2 if line.startswith("https://127.0.0.1:1/#connect=gateway."))
    match2 = re.fullmatch(r"https://127\.0\.0\.1:1/#connect=gateway\.([A-Za-z0-9_-]+)\.([0-9a-f]{64})", url_line2)
    assert match2, url_line2
    cert2, claim2 = match2.groups()
    assert cert2 == cert1 and claim2 != claim1
    proc2.terminate()
    proc2.wait(timeout=10)
    print("symbioted up initialization, clean registration link and claim rotation passed")


def exercise(root, stack):
    gateway, client, relay, files = (root / name for name in ("gateway", "client", "relay", "project"))
    files.mkdir()
    os.environ["SYMBIOTE_PICKER_ROOT"] = str(root)
    run("identity", gateway, "gateway.example.test")
    for suffix in ("pem", "key"):
        (gateway / ("identity." + suffix)).rename(gateway / ("https." + suffix))
    g = setup(stack, "gateway", gateway)
    assert "project" in {entry["name"] for entry in g("directories")["entries"]}
    assert g("directories", folder="project")["parent"] == ""
    g("directories", 400, folder="../")
    g("directories", 400, folder="gateway")
    if os.name != "nt":
        (root / "alias").symlink_to(files)
        g("directories", 400, folder="alias")
    g("initialize", 400, ip="127.0.0.1", owner="ari", origin="https://gateway.example.test")
    g("initialize", ip="100.64.0.42", owner="ari", origin="https://gateway.example.test:8443")
    profile = dict(endpoint="http://example.test/v1", model="test", destination="local",
                   outbound="prompt_only", features=[], context_tokens=8192)
    g("profile", 400, id="chat", owner="ari", daily_runs=5, profile=profile)
    assert not (gateway / "profiles.json").exists()
    profile["endpoint"] = "http://127.0.0.1:11434/v1"
    # Exercise a credential path with spaces, including the owner and link checks.
    key = gateway / "model key"
    # Reuse the explicitly private ACL even if the Windows test runner is elevated.
    fixture = gateway / "fixture"
    run("identity", fixture, "unused.test")
    (fixture / "identity.key").rename(key)
    key.write_text("fixture", encoding="ascii")
    alias = gateway / "alias"
    os.link(key, alias)
    profile["secret_file"] = str(key)
    g("profile", 400, id="chat", owner="ari", daily_runs=5, profile=profile)
    alias.unlink()
    profile.update(outbound="workspace", features=["read", "host", "sandbox"])
    g("profile", id="chat", owner="ari", daily_runs=5, profile=profile)
    g("profile", 400, id="chat", owner="ari", daily_runs=5, profile=profile)

    if g("info")["combined"]:
        g("local_workspace", worker="alpha", workspace=str(files))
        access = dict(actor="ari", segment="lab", model="chat", worker="alpha")
        g("grant", **access)
        assert not g("info")["commands"]
        g("grant", 400, execution="host", approval="unattended,manage", **access)
        for execution, approval in [("host", "unattended"), ("sandbox", "task"), ("host", "ask")]:
            change = dict(access, execution=execution, approval=approval)
            g("grant", **change)
            assert g("info")["commands"] == [change]
        g("grant", execution="disabled", **access)
        assert not g("info")["commands"]

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        address = "127.0.0.1:" + str(probe.getsockname()[1])
    pin = run("relay-init", relay)
    pem = (relay / "identity.pem").read_text()
    g("relay", 400, address=address, pin="0" * 64, pem=pem)
    g("relay", address=address, pin=pin, pem=pem)
    c = setup(stack, "client", client)
    request = c("info")
    g("preview", 400, code=request["code"])
    nexus_gw = setup(stack, "gateway", root / "nexus-gw")
    nexus_gw("initialize", network="nexus", owner="ari")
    assert nexus_gw("preview", code=request["code"])["check"] == request["check"]
    nexus_gw("approve", 400, code=request["code"], check="wrong")
    reply = nexus_gw("approve", code=request["code"], check=request["check"])
    assert c("preview", code=reply["code"])["check"] == reply["check"]
    c("accept", **reply)
    print("One-use setup, origins, profiles, directories, relay and chat client pairing passed")


def direct(root, stack, network):
    gateway, files = (root / name for name in ("gateway", "files"))
    files.mkdir()
    g = setup(stack, "gateway", gateway)
    for mode, ip in [("lan", "0.0.0.0"), ("lan", "8.8.8.8"), ("lan", "100.64.1.1"),
                     ("local", "10.1.2.3"), ("nexus", "127.0.0.1"), ("bad", "127.0.0.1")]:
        g("initialize", 400, network=mode, owner="ari", ip=ip)
    extra = {}
    if network == "lan":
        extra["ip"] = os.environ["SYMBIOTE_TEST_LAN"]
        assert extra["ip"] in [entry["ip"] for entry in g("info")["lan"]]
    invite = g("initialize", network=network, owner="ari", **extra)["invite"]
    assert not (gateway / "https.key").exists()
    cfg = g("info")
    assert cfg["network"] == network
    if network == "local":
        assert not cfg["browser_providers"]
        g("browser_providers", enabled=True)
        assert g("info")["browser_providers"]
        g("browser_providers", enabled=False)
        if cfg["combined"]:
            project = root / "combined"
            project.mkdir()
            g("local_workspace", 400, worker="local", workspace=str(root))
            g("local_workspace", 400, worker="local", workspace=str(gateway))
            g("local_workspace", worker="local", workspace=str(project))
            assert g("info")["workspaces"][0]["execution"] == "disabled"
            g("local_workspace", 400, worker="local", workspace=str(files))
            g("local_workspace", worker="local", enabled=False)
            assert not g("info")["workspaces"][0]["enabled"]
            g("local_workspace", worker="local", enabled=True)
            assert g("info")["workspaces"][0]["enabled"]
        profile = dict(endpoint="https://api.example.test/v1/", model="test", destination="hosted",
                       outbound="prompt_only", features=[], context_tokens=8192)
        g("profile", id="private", owner="ari", daily_runs=3, key="test-secret", profile=profile)
        saved = (gateway / "profiles.json").read_text()
        assert "test-secret" not in saved and "test-secret" not in json.dumps(g("info"))
        key = Path(json.loads(saved)["private"]["secret_file"])
        assert key.parent.samefile(gateway) and key.read_text() == "test-secret"
        auth = urlsplit(g("chatgpt_login")["url"])
        params = parse_qs(auth.query)
        callback = urlsplit(params["redirect_uri"][0])
        assert auth.hostname == "auth.openai.com" and callback.hostname == "127.0.0.1"
        assert params["code_challenge_method"] == ["S256"]
        state = params["state"][0]
        for challenge, expected in [("wrong", 403), (state, 400), (state, 403)]:
            http = HTTPConnection(callback.netloc, timeout=3)
            try:
                http.request("GET", callback.path + "?error=access_denied&state=" + challenge)
                assert http.getresponse().status == expected
            finally:
                http.close()
        assert not (gateway / "chatgpt.json").exists()
        print("Gateway workspace, private provider files and single-use callback denial passed")
    url = urlsplit(cfg["origin"])
    assert url.scheme == "http" and url.hostname.endswith(".localhost")
    g("start", 400, relay=True)
    if network == "lan":
        client = root / "chat"
        c = setup(stack, "client", client)
        request = c("info")
        answer = g("approve", code=request["code"], check=request["check"])
        c("accept", **answer)
        start(stack, "serve", gateway, "--headless")
        c("start")
    else:
        g("start")
    for _ in range(100):
        with socket.socket() as probe:
            if probe.connect_ex(("127.0.0.1", url.port)) == 0:
                break
        time.sleep(0.05)

    def chat(host, origin):
        conn = SetupConnection("127.0.0.1", url.port, timeout=8)
        conn.request("POST", "/auth", json.dumps(dict(op="begin", user="ari", invite=invite)),
                     {"Host": host, "Origin": origin, "Content-Type": "application/json"})
        response = conn.getresponse()
        result = response.status, response.read()
        conn.close()
        return result

    assert chat("other.example", cfg["origin"])[0] == 403
    assert chat(url.netloc, "http://other.localhost")[0] == 403
    status, body = chat(url.netloc, cfg["origin"])
    assert status == 200 and json.loads(body)["options"]["publicKey"]["rp"]["id"] == url.hostname
    print(network, "setup, chat origin protection and registration challenge passed")


if __name__ == "__main__":
    if os.name != "nt":
        os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        check_up(Path(tmp), stack)
    for mode in ["local"] + (["lan"] if os.environ.get("SYMBIOTE_TEST_LAN") else []):
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            direct(Path(tmp), stack, mode)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        exercise(Path(tmp), stack)
