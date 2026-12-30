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


def start(stack, *args):
    cli = [sys.argv[2], "shared"] if args[0] == "setup-worker" and len(sys.argv) > 2 else CLI
    process = stack.enter_context(subprocess.Popen(cli + list(args), stdout=subprocess.PIPE, text=True))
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


def exercise(root, stack):
    gateway, worker, relay, files = (root / name for name in ("gateway", "worker", "relay", "project"))
    files.mkdir()
    os.environ["SYMBIOTE_PICKER_ROOT"] = str(root)
    run("identity", gateway, "gateway.example.test")
    for suffix in ("pem", "key"):
        (gateway / ("identity." + suffix)).rename(gateway / ("https." + suffix))
    g = setup(stack, "gateway", gateway)
    w = setup(stack, "worker", worker)
    assert "project" in {entry["name"] for entry in w("directories")["entries"]}
    assert w("directories",folder="project")["parent"] == ""
    w("directories",400,folder="../")
    w("directories",400,folder="worker")
    if os.name != "nt":
        (root/"alias").symlink_to(files)
        w("directories",400,folder="alias")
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
    profile.update(outbound="workspace",features=["read","host","sandbox"])
    g("profile", id="chat", owner="ari", daily_runs=5, profile=profile)
    g("profile", 400, id="chat", owner="ari", daily_runs=5, profile=profile)

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        address = "127.0.0.1:" + str(probe.getsockname()[1])
    pin = run("relay-init", relay)
    pem = (relay / "identity.pem").read_text()
    g("relay", 400, address=address, pin="0"*64, pem=pem)
    g("relay", address=address, pin=pin, pem=pem)
    request = w("request", worker="alpha")
    assert g("preview", code=request["code"])["check"] == request["check"]
    g("approve", 400, code=request["code"], check="wrong")
    assert not g("info")["targets"]
    first = g("approve", relay=True, **request)
    reply = g("approve", relay=True, **request)
    assert first != reply
    assert w("preview", worker="alpha", code=reply["code"])["check"] == reply["check"]
    w("preview", 400, worker="beta", code=reply["code"])
    policy = dict(worker="alpha", sections=[], independent=False, patch=False, test=False)
    w("accept", 400, workspace=str(files), label=" ", **reply, **policy)
    w("accept", 400, workspace=str(root), label="Project", **reply, **policy)
    assert not (worker / "worker.json").exists()
    w("accept", workspace=str(files), label="Project", **reply, **policy)
    w("policy", id="alpha", workspace=str(root), **policy)
    assert w("info")["policy"]["workspace"] == str(files)
    assert w("info")["policy"]["label"] == "Project"
    assert w("info")["policy"]["execution"] == "disabled"
    w("policy", 400, id="alpha", execution="invalid", **policy)
    w("policy", 400, id="alpha", execution="host", approval="anything", **policy)
    w("policy", id="alpha", execution="sandbox", approval="ask", **policy)
    assert w("info")["policy"]["execution"] == "sandbox"
    w("policy", id="alpha", execution="host", approval="task", **policy)
    assert w("info")["policy"]["approval"] == "task"
    access = dict(actor="ari", segment="lab", model="chat", worker="alpha")
    g("grant", **access)
    assert not g("info")["commands"]
    g("grant", 400, execution="host", approval="unattended,manage", **access)
    for execution, approval in [("host","unattended"), ("sandbox","task"), ("host","ask")]:
        change = dict(access, execution=execution, approval=approval)
        g("grant", **change)
        assert g("info")["commands"] == [change]
    g("grant", execution="disabled", **access)
    assert not g("info")["commands"]

    agent = g("info")["link"]["pin"]
    run("relay-register", relay, gateway / "link/identity.pem", agent)
    run("relay-register", relay, worker / "link/identity.pem", w("info")["link"]["pin"], agent)
    start(stack, "relay-serve", relay, address)
    start(stack, "serve", gateway, "--relay-only", gateway / "link")
    w("start", relay=True)
    for _ in range(200):
        if not (worker / "invite").exists():
            break
        time.sleep(.1)
    assert not (worker / "invite").exists(), "Gateway did not accept the worker"
    g("approve", 400, relay=True, **request)
    w.process.terminate()
    w.process.wait(timeout=10)
    w = setup(stack, "worker", worker)
    original = w("info")["policy"]
    additional = w("request", worker="alpha")
    g("approve",400,**additional)
    answer = g("approve",publish=True,**additional)
    w("accept",worker="alpha",**answer)
    assert w("info")["publishing"] and w("info")["policy"] == original
    assert not (worker / "invite").exists()
    print("Existing machine enabled publishing without changing its workspace")
    other = root / "other"
    other.mkdir()
    folder_id = w("add_folder",label="Other",workspace=str(other))["id"]
    w("policy",id=folder_id,**policy)
    w("remove_folder",id="alpha")
    assert w("info")["publishing"] and "workspace" not in w("info")["policy"]
    assert w("info")["workspaces"][0]["worker"] == folder_id
    w("remove_folder",id=folder_id)
    assert not w("info")["workspaces"]
    assert files.exists() and other.exists()
    print("One-use setup, origins, profiles, immutable root, relay and mTLS pairing passed")


def direct(root, stack, network):
    gateway, worker, files = (root / name for name in ("gateway", "worker", "files"))
    files.mkdir()
    g = setup(stack, "gateway", gateway)
    w = setup(stack, "worker", worker)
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
            g("local_workspace", worker="local",enabled=False)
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
        print("Gateway worker, private provider files and single-use callback denial passed")
    url = urlsplit(cfg["origin"])
    assert url.scheme == "http" and url.hostname.endswith(".localhost")
    request = w("request", worker="studio")
    g("approve", 400, relay=True, **request)
    reply = g("approve", **request)
    assert w("preview", worker="studio", code=reply["code"])["network"] == network
    w("accept", worker="studio", label="Project", workspace=str(files), sections=[], patch=False, test=False,
      independent=False, **reply)
    assert w("info")["policy"]["network"] == network
    g("grant", worker="studio", actor="ari", segment="lab", model="mock")
    g("start", 400, relay=True)
    w("start", 400, relay=True)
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
    w("start")
    for _ in range(100):
        if not (worker / "invite").exists():
            break
        time.sleep(.1)
    assert not (worker / "invite").exists(), "worker not enrolled"

    def chat(host, origin):
        conn = SetupConnection("127.0.0.1", url.port, timeout=8)
        conn.request("POST", "/auth", json.dumps(dict(op="begin", user="ari", invite=invite)),
                     {"Host":host, "Origin":origin, "Content-Type":"application/json"})
        response = conn.getresponse()
        result = response.status, response.read()
        conn.close()
        return result

    assert chat("other.example", cfg["origin"])[0] == 403
    assert chat(url.netloc, "http://other.localhost")[0] == 403
    status, body = chat(url.netloc, cfg["origin"])
    assert status == 200 and json.loads(body)["options"]["publicKey"]["rp"]["id"] == url.hostname
    print(network, "setup, mTLS worker, chat origin protection and registration challenge passed")


if __name__ == "__main__":
    if os.name != "nt":
        os.umask(0o077)
    for mode in ["local"] + (["lan"] if os.environ.get("SYMBIOTE_TEST_LAN") else []):
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            direct(Path(tmp), stack, mode)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        exercise(Path(tmp), stack)
