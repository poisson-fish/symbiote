"""Phase 8 checks inside the disposable, offline shared rehearsal."""
import fcntl
import json
import os
import pty
import select
import struct
import subprocess
import termios
import threading
import uuid

from terminal_screen import visible_text


def cli(args, success=True):
    result = subprocess.run(args, capture_output=True, text=True, timeout=15)
    assert (result.returncode == 0) == success, (args[1:3], result.stderr[:150])
    return result.stdout


def terminal(t, args, *expected):
    rows, cols = 32, 120
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    proc = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave,
                            env=dict(os.environ, TERM="xterm-256color"))
    t.procs.append(proc)
    os.close(slave)
    output = bytearray()

    def ready():
        if select.select([master], [], [], .03)[0]:
            output.extend(os.read(master, 65536))
        text = visible_text(output, rows, cols)
        return all(word.encode() in text for word in (*expected, "Entersend"))

    try:
        t.until(ready)
        os.write(master, b"\x11")
        assert proc.wait(timeout=5) == 0
    finally:
        os.close(master)


def hosts(t, west):
    before = len(t.requests)
    store = t.root / "host-store"
    hosts = [t.TUI, "hosts", "--store", store]
    shared = [t.TUI, "shared", "--store", store]
    new = shared + ["--worker", "alpha", "--new"]
    for host, name in [(t, "home"), (west, "west")]:
        client = host.root / "paired.json"
        host.private(client, dict(origin=host.ORIGIN, ip=host.IP, token=host.ari["token"],
                                  ca=(host.gateway / "https.pem").read_text()))
        cli(hosts + ["add", name, "--client", client])
        cli(hosts + ["add", "duplicate", "--client", client], False)
    listing = json.loads(cli(hosts + ["list"]))
    assert listing["preferred"] == "home"
    assert set(listing["hosts"]) == {"home", "west"}
    ids = [h["discovery"]["agent_host"]["id"] for h in listing["hosts"].values()]
    assert len(set(ids)) == 2
    assert ids[0] != t.discover(t.sam)["agent_host"]["id"]
    assert all(p["direct"] for p in t.discover(t.ari)["providers"])
    cli(hosts + ["prefer", "home", "--provider", "alpha/fixture"], False)
    cli(hosts + ["prefer", "home", "--provider", "fixture"])
    terminal(t, new, t.ORIGIN, "fixtureviagateway")
    session = t.http("/v1/sessions", who=t.ari)["sessions"]
    # Other turns may sort ahead of a just-created, empty chat.
    session, = [s["session"] for s in session if (store / ("session-" + s["session"])).exists()]
    t.replies.put("original-host")
    t.submit(t.ari, session, "Where?")
    assert "original-host" in str(t.collect(t.second, session))
    terminal(t, new + ["--host", "west"], west.ORIGIN, "mockviagateway")
    assert json.loads(cli(shared + ["--list"]))["agent_host"]["origin"] == t.ORIGIN
    cli(hosts + ["prefer", "west", "--provider", "mock"])
    terminal(t, new, west.ORIGIN, "mockviagateway")
    terminal(t, new + ["--host", "home", "--provider", "mock"], t.ORIGIN, "mockviagateway")
    reopen = shared + ["--session", session]
    terminal(t, reopen, session, t.ORIGIN, "original-host", "fixtureviagateway")
    cli(reopen + ["--host", "west"], False)
    cli(reopen + ["--provider", "mock"], False)
    cli(shared + ["--session", str(uuid.uuid4())], False)
    t.command(t.ari, "open", "?agent=" + ids[1], 403, session=dict(id=session), after=0)
    t.command(t.ari, "open", "?agent=" + ids[0] + "&worker=alpha&profile=mock&choice=wrong",
              403, session="new", after=0)
    t.admin("revoke", "ari", "lab", "alpha", "model-fixture")
    cli(new + ["--host", "home"], False)
    assert json.loads(cli(hosts + ["list"]))["hosts"]["home"]["preferred_provider"] is None
    t.admin("grant", "ari", "lab", "alpha", "model-fixture")
    original = (t.root / "paired.json").read_text()
    t.private(t.root / "paired.json", (west.root / "paired.json").read_text())
    cli(reopen, False)
    assert json.loads(cli(hosts + ["list"]))["hosts"]["home"] == {"available": False}
    t.private(t.root / "paired.json", original)
    cli(hosts + ["remove", "home"])
    cli(reopen, False)
    cli(hosts + ["add", "restored", "--client", t.root / "paired.json"])
    terminal(t, reopen, session, t.ORIGIN, "original-host")
    assert len(t.requests) == before + 1
    for file in store.iterdir():
        assert file.stat().st_mode & 0o077 == 0
        for secret in (t.ari["token"], west.ari["token"], "test-key", "BEGIN CERTIFICATE", "original-host"):
            assert secret not in file.read_text() and secret not in str(listing)
    print("PASS  host choice, overrides, scoped pins, changed client, removal and zero-call replay", flush=True)


def subscription(t, identity, start):
    from check_phase7 import stream
    node = t.root / "subscriber"
    public, pin = identity(node)
    t.private(node / "invite", t.admin("enroll-provider", "signed", public, pin))
    uid = t.admin("account-id", "ari")
    persons = [uid, t.admin("account-id", "sam")]
    pub = dict(owner=uid, owner_issuer=t.gateway_pin, billing_owner="ari",
               subscription=dict(adapter="ollama_cloud", model="example:cloud", context_tokens=4096))
    t.private(node / "provider.json", dict(
        provider="signed", enabled=True, gateway=f"{t.IP}:{t.ws}",
        profiles=dict(plan=pub, local=dict(owner=uid, billing_owner="ari"), key=dict(owner=uid, billing_owner="ari")),
        grants=[dict(issuer=t.gateway_pin, account=account, profiles=dict(plan=["lab"], local=["lab"], key=["lab"]))
                for account in persons]))
    local = dict(
        model="local", destination="local", endpoint=f"http://127.0.0.1:{t.provider.server_port}/v1",
        features=[], outbound="prompt_only", context_tokens=4096)
    t.private(node / "model.key", "test-key")
    t.private(node / "profiles.json", dict(local=local, key=dict(local, secret_file=str(node / "model.key"))))
    for actor in ("ari", "sam"):
        t.admin("grant-provider", "signed", actor)
        t.admin("grant", actor, "lab", "alpha", "model-signed/plan,model-signed/local,model-signed/key")
    calls = []
    marker = "NEVER-SHOW-SIGNIN-URL"

    class Ollama(t.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            assert not self.headers.get("Authorization") and not self.headers.get("Cookie")
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert body["model"] == "example:cloud" and "tools" not in body
            assert all(uid not in str(body) for uid in persons)
            calls.append(self.server.status)
            if self.server.status == 200:
                return stream(dict(content="authorized"))(self)
            self.send_response(self.server.status)
            self.end_headers()
            self.wfile.write(json.dumps(dict(signin_url=marker)).encode())

    before = len(t.requests)
    with t.ThreadingHTTPServer(("127.0.0.1", 11434), Ollama) as app:
        app.status = 200
        threading.Thread(target=app.serve_forever, daemon=True).start()
        proc = start(node)
        listing = t.discover(t.ari)
        plan, = [m for m in listing["workers"][0]["models"] if m["selector"] == "signed/plan"]
        assert plan["origin"] == "https://ollama.com" and plan["destination"] == "hosted"
        assert plan["subscription"] == "ollama_cloud" and plan["outbound"] == "prompt_only"
        assert "signed" not in str(t.discover(t.sam))
        t.chat(t.sam, profile="signed/plan", status=403)
        session = t.chat(t.ari, profile="signed/plan")
        t.share(session, "contribute")
        t.submit(t.sam, session, status=403)
        assert not calls
        after = 0
        for status in (200, 401, 403, 200):
            app.status = status  # Sign-out and sign-in happen only on B.
            t.submit(t.ari, session, "Only this request")
            events = t.collect(t.second, session, after)
            after = events[-1]["sequence"]
            reason = events[-1]["kind"]["reason"]
            if status == 200:
                assert reason == "complete" and "authorized" in str(events)
            else:
                assert reason == "paused" and "ollama signin" in str(events)
            assert marker not in str(events)
            assert t.command(t.ari, "open", session=dict(id=session), after=0)["session"] == session
        assert calls == [200, 401, 403, 200] and len(t.requests) == before
        app.shutdown()
    # Even with no signed-in app, local and API-key profiles remain usable.
    for selector in ("signed/local", "signed/key"):
        session = t.chat(t.ari, profile=selector)
        t.replies.put("independent")
        t.submit(t.ari, session)
        assert t.collect(t.ari, session)[-1]["kind"]["reason"] == "complete"
    assert [auth for _, auth in t.requests[before:]] == [None, "Bearer test-key"]
    t.admin("unpair-provider", "signed")
    assert proc.wait(timeout=4) != 0
    assert marker not in proc.stderr.read() and marker.encode() not in (t.gateway / "shared.sqlite3").read_bytes()
    print("PASS  personal subscription, expiry, provider sign-in, contributor denial and no fallback", flush=True)
