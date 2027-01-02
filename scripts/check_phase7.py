"""Private provider enrollment, discovery and inference with disposable peers."""
import json
import os
from pathlib import Path
import runpy
import select
import shutil
import sqlite3
import ssl
import subprocess
import threading
import uuid


def enrollment(t, personal):
    before = len(t.requests)
    ari = t.admin("account-id", "ari")
    sam = t.admin("account-id", "sam")
    assert ari != sam

    # Reuse a live worker's label so a role collision cannot go unnoticed.
    name = "alpha"
    node = t.root / "provider"
    other = t.root / "new-provider"
    connected = "Provider connected."

    def identity(directory):
        pin = t.admin("provider-identity", directory=directory)
        public = t.root / (directory.name + ".pem")
        shutil.copy(directory / "identity.pem", public)
        public.chmod(0o644)
        shutil.copy(t.gateway / "identity.pem", directory / "gateway.pem")
        return public, pin

    def snapshot(enrolled):
        invalidate = runpy.run_path(str(Path(__file__).with_name("gateway-state.py")))["invalidate"]
        with sqlite3.connect(t.gateway / "shared.sqlite3") as source, sqlite3.connect(":memory:") as copy:
            source.backup(copy)
            invalidate(copy)
            assert bool(copy.execute("SELECT 1 FROM providers").fetchone()) == enrolled
            assert bool(copy.execute("SELECT 1 FROM provider_grants").fetchone()) == enrolled
            assert copy.execute("SELECT 1 FROM grants WHERE worker=?", [name]).fetchone()

    def policy(directory, account=ari, host=t.gateway_pin, enabled=True):
        temp = directory / "next.json"
        t.private(temp, dict(provider=name, gateway=f"{t.IP}:{t.ws}", enabled=enabled,
                             grants=[dict(issuer=host, account=account)]))
        t.service_files(temp, 1002)
        temp.replace(directory / "provider.json")

    def rejected(directory):
        t.service_files(directory, 1002)
        result = subprocess.run(t.as_uid(1002) + [t.PROVIDER_BIN, "shared", "connect-provider", directory],
                                capture_output=True, text=True, timeout=6)
        assert result.returncode and not result.stdout and connected not in result.stderr
        assert invitation not in result.stderr

    def start(directory, *host):
        t.service_files(directory, 1002)
        proc = subprocess.Popen(t.as_uid(1002) + [t.PROVIDER_BIN, "shared", "connect-provider", directory, *host],
                                stderr=subprocess.PIPE, text=True)
        t.procs.append(proc)
        assert select.select([proc.stderr], [], [], 6)[0]
        assert proc.stderr.readline().strip() == connected
        assert not (directory / "invite").exists()
        return proc

    def stopped(proc):
        assert proc.wait(timeout=4) != 0
        assert invitation not in proc.stderr.read()
        assert t.online(t.ari, name)

    def denied_admin(command, public, pin):
        result = subprocess.run(t.as_uid(1001) + [t.BIN, "shared", command, t.gateway,
                                                  "unused", public, pin], capture_output=True)
        assert result.returncode and not result.stdout

    public, pin = identity(node)
    replacement, new_pin = identity(other)
    with sqlite3.connect(t.gateway / "shared.sqlite3") as db:
        worker_pin, = db.execute("SELECT fingerprint FROM workers WHERE name=?", [name]).fetchone()
    denied_admin("enroll-provider", t.root / "alpha.pem", worker_pin)
    denied_admin("enroll-provider", public, new_pin)
    denied_admin("enroll", public, pin)
    invitation = t.admin("enroll-provider", name, public, pin)
    ticket = node / "invite"
    t.private(ticket, invitation)
    policy(node)
    rejected(node)  # Existing worker grants confer no provider access.
    t.admin("grant-provider", name, "ari")
    policy(node, host=new_pin)
    rejected(node)
    # Same address, fresh gateway key. Even a locally granted issuer must
    # match the actual server before the invitation can leave the provider.
    impostor = t.root / "impostor"
    impostor_pin = t.admin("identity", t.IP, directory=impostor)
    shutil.copy(impostor / "identity.pem", node / "gateway.pem")
    policy(node, host=impostor_pin)
    rejected(node)
    shutil.copy(t.gateway / "identity.pem", node / "gateway.pem")
    policy(node, account=sam)
    rejected(node)
    policy(other)
    t.private(other / "invite", invitation)
    rejected(other)  # Valid invitation, wrong TLS client.
    assert ticket.read_text() == invitation
    snapshot(False)

    policy(node)
    proc = start(node)
    snapshot(True)
    t.admin("revoke-provider", name, "ari")
    stopped(proc)
    rejected(node)
    t.admin("grant-provider", name, "ari")
    t.private(ticket, invitation)
    rejected(node)  # Replay after the original connection has closed.
    ticket.unlink()
    proc = start(node)
    policy(node, enabled=False)
    stopped(proc)
    rejected(node)
    policy(node)
    proc = start(node)
    print("PASS  provider role, both pins, account grants, single-use invitation and local disablement", flush=True)

    invitation = t.admin("rotate-provider", name, replacement, new_pin)
    stopped(proc)
    rejected(node)
    t.private(other / "invite", invitation)
    proc = start(other)
    t.admin("unpair-provider", name)
    stopped(proc)
    rejected(other)
    with sqlite3.connect(t.gateway / "shared.sqlite3") as db:
        assert not db.execute("SELECT 1 FROM provider_grants").fetchall()
        assert db.execute("SELECT 1 FROM grants WHERE worker=?", [name]).fetchone()
    assert len(t.requests) == before
    print("PASS  provider rotation, live unpair, old-key rejection, worker isolation and zero inference", flush=True)
    discovery(t, personal, identity, start)
    inference(t, identity, start)
    import phase7_rehearsal
    phase7_rehearsal.race(t, identity, start)
    import check_phase8
    check_phase8.subscription(t, identity, start)
    if t.SPLIT:
        phase7_rehearsal.reconcile(t, personal, identity, start)


def discovery(t, personal, identity, start):
    before = len(t.requests)
    ari = t.admin("account-id", "ari")
    sam = t.admin("account-id", "sam")
    secret = "SYNTHETIC-ONLY-ON-B"
    origin = f"http://127.0.0.1:{t.provider.server_port}"
    profile = dict(model="fixture-remote", destination="local", endpoint=origin + "/private-path/v1",
                   features=["usage"], outbound="prompt_only", context_tokens=8192)
    db_path = t.gateway / "shared.sqlite3"
    client = t.root / "discovery-client.json"
    t.private(client, dict(origin=t.ORIGIN, ip=t.IP, ca=(t.gateway / "https.pem").read_text(),
                           token=t.ari["token"]))
    cli = [t.TUI, "shared", "--client", client]

    def save(path, data):
        temp = path.with_suffix(".tmp")
        t.private(temp, data)
        t.service_files(temp, 1002)
        temp.replace(path)

    def configure(node, device, model=profile, billing="ari", owner=ari):
        save(node / "profiles.json", dict(fixture=dict(model, secret_file=str(node / "secret.key"))))
        save(node / "provider.json", dict(
            provider=device, enabled=True, gateway=f"{t.IP}:{t.ws}",
            profiles=dict(fixture=dict(billing_owner=billing, owner=owner)),
            grants=[dict(issuer=t.gateway_pin, account=uid, profiles=dict(fixture=["lab"]))
                    for uid in (ari, sam)]))

    def launch(device, rotate=False):
        node = t.root / (device + ("-rotated" if rotate else ""))
        public, pin = identity(node)
        invite = t.admin("rotate-provider" if rotate else "enroll-provider", device, public, pin)
        t.private(node / "invite", invite)
        t.private(node / "secret.key", secret)
        for actor in ("ari", "sam"):
            t.admin("grant-provider", device, actor)
        configure(node, device)
        return node, start(node)

    def stopped(proc):
        assert proc.wait(timeout=4) != 0
        errors = proc.stderr.read()
        assert secret not in errors and "private-path" not in errors

    def latest(selector, who=t.ari, status=200):
        result = t.command(who, "open", "?worker=alpha&profile=" + selector, status,
                           session="latest", after=0)
        return result and result["session"]

    def sessions(who=t.ari):
        return {s["session"]: s["profile"] for s in t.http("/v1/sessions", who=who)["sessions"]}

    def replay(who, session, expected):
        assert sessions(who)[session] == expected
        assert t.command(who, "open", session=dict(id=session), after=0)["session"] == session
        page = t.http("/v1/sync?session=" + session, who=who)
        assert "saved notice" in page["frames"][0]
        conn, response = t.events(who, session)
        try:
            assert response.headers["x-symbiote-history-only"] == ("1" if expected == "history only" else None)
            label = response.headers["x-symbiote-target"]
            assert page["target"] == label
            if expected == "history only":
                assert label == f"{who['actor']} / lab / alpha / history only"
            else:
                assert all(v in label for v in ("via gpu", origin, "fixture-remote", "billing ari",
                                                 "prompt_only", "usage", "8192"))
        finally:
            response.close()
            conn.close()
        assert t.collect(who, session, stop="ready")[0]["kind"]["message"] == "saved notice"
        if expected == "history only":
            t.submit(who, session, status=403)

    node, proc = launch("gpu")
    _, other = launch("spare")
    # Existing model-fixture grants are direct only. Both devices advertise
    # the very same model and private endpoint to the same account.
    assert "fixture-remote" not in str(t.discover(t.ari))
    latest("gpu/fixture", status=403)
    permission = "model-gpu/fixture,model-spare/fixture"
    for actor in ("ari", "sam"):
        t.admin("grant", actor, "lab", "alpha", permission)
    t.admin("grant", "ari", "personal", "beta", permission)
    for who in (t.sam, personal):
        assert "fixture-remote" not in str(t.discover(who))
    latest("gpu/fixture", t.sam, 403)
    t.chat(personal, "beta", "gpu/fixture", status=403)
    listing = subprocess.check_output(cli + ["--list"], text=True)
    assert not any(s in listing for s in (ari, sam, secret, "secret.key", "private-path",
                                           "secret_file", "ca_file", "revision", "binding", "issuer"))
    worker = json.loads(listing)["workers"][0]
    models = {m["selector"]: m for m in worker["models"]}
    assert set(models) == set(worker["profiles"])
    assert models["fixture"]["provider"] == "gateway"
    for device in ("gpu", "spare"):
        selector = device + "/fixture"
        assert models[selector] == dict(selector=selector, name="fixture", provider=device,
                                        billing_owner="ari", origin=origin, model=profile["model"],
                                        destination="local", features=["usage"],
                                        outbound="prompt_only", context_tokens=8192)
    direct, first, second = map(latest, ("fixture", "gpu/fixture", "spare/fixture"))
    assert len({first, second, direct}) == 3
    assert latest("gpu/fixture") == first and latest("spare/fixture") == second
    t.command(t.ari, "open", "?worker=alpha&profile=spare/fixture", 403,
              session=dict(id=first), after=0)
    # Seed an event so discovery and replay must still make zero model calls.
    saved = dict(session=first, run=str(uuid.uuid4()), sequence=1,
                 kind=dict(type="notice", message="saved notice"))
    with sqlite3.connect(db_path) as db:
        db.execute("INSERT INTO events VALUES(?,1,?)",
                   (first, (json.dumps(dict(version=1, body=saved)) + "\n").encode()))
        pins = dict(db.execute("SELECT session, provider_binding FROM scopes"))
        assert pins[direct] is None and pins[first] and pins[second] and pins[first] != pins[second]
    replay(t.second, first, "gpu/fixture")
    terminal(t, cli, first)
    t.share(first, "contribute")
    replay(t.sam, first, "history only")
    t.http("/v1/prompt", dict(session=first, action=dict(op="show")), t.sam, 403)
    t.share(first, "remove")
    t.admin("revoke", "ari", "lab", "alpha", "model-gpu/fixture")
    replay(t.ari, first, "history only")
    latest("gpu/fixture", status=403)
    t.admin("grant", "ari", "lab", "alpha", "model-gpu/fixture")
    t.admin("revoke-provider", "gpu", "ari")
    assert "gpu/fixture" not in str(t.discover(t.ari))
    stopped(proc)
    replay(t.ari, first, "history only")
    assert latest("spare/fixture") == second
    t.admin("grant-provider", "gpu", "ari")
    # Credential material, including a rotated key, never determines the pin.
    save(node / "secret.key", secret + "-rotated")
    proc = start(node)
    assert latest("gpu/fixture") == first
    replay(t.ari, first, "gpu/fixture")
    from check_phase8 import cli as run_cli
    store = t.root / "preferred-model"
    hosts = [t.TUI, "hosts", "--store", store]
    run_cli(hosts + ["add", "home", "--client", client])
    run_cli(hosts + ["prefer", "home", "--provider", "gpu/fixture"])
    print("PASS  two provider pins, direct namesake, private metadata, scoped listing and replay", flush=True)

    seen = {direct, first, second}
    for change in [dict(billing="team"), dict(owner=None),
                   dict(model=dict(profile, endpoint=origin + "/other/v1")),
                   dict(model=dict(profile, model="another-model")),
                   dict(model=dict(profile, outbound="workspace"))]:
        configure(node, "gpu", **change)
        stopped(proc)
        proc = start(node)
        previous = sessions()
        run_cli([t.TUI, "shared", "--store", store, "--worker", "alpha", "--new"], False)
        assert sessions() == previous
        current = latest("gpu/fixture")
        assert current not in seen
        seen.add(current)
        replay(t.ari, first, "history only")
        if change == dict(owner=None):
            assert "gpu/fixture" in t.discover(t.sam)["workers"][0]["profiles"]
        else:
            latest("gpu/fixture", t.sam, 403)

    anchor = node / "anchor.pem"
    save(anchor, (t.gateway / "https.pem").read_text())
    private_model = dict(profile, endpoint="https://model.example/private-path/v1",
                         destination="tailnet", tailnet_ip="100.64.0.43", ca_file=str(anchor))
    configure(node, "gpu", model=private_model)
    stopped(proc)
    proc = start(node)
    tls = latest("gpu/fixture")
    assert "https://model.example" in str(t.discover(t.ari))
    save(anchor, (t.gateway / "identity.pem").read_text())
    stopped(proc)
    proc = start(node)
    new_anchor = latest("gpu/fixture")
    configure(node, "gpu", model=dict(private_model, tailnet_ip="100.64.0.44"))
    stopped(proc)
    proc = start(node)
    new_ip = latest("gpu/fixture")
    assert len({tls, new_anchor, new_ip} - seen) == 3
    assert sessions()[tls] == sessions()[new_anchor] == "history only"
    # Replace the identity and restore identical settings. The old binding
    # must remain history-only, even with its original destination revision.
    _, rotated = launch("gpu", rotate=True)
    stopped(proc)
    assert latest("gpu/fixture") not in seen
    replay(t.ari, first, "history only")
    assert latest("fixture") == direct
    for device, peer in (("gpu", rotated), ("spare", other)):
        t.admin("unpair-provider", device)
        stopped(peer)
    replay(t.ari, first, "history only")
    latest("gpu/fixture", status=403)
    with sqlite3.connect(db_path) as db:
        assert not db.execute("SELECT 1 FROM runs").fetchone()
    data = db_path.read_bytes()
    assert all(s.encode() not in data for s in (secret, "secret.key", "private-path"))
    assert len(t.requests) == before
    print("PASS  reconnect, key rotation, owner, billing, endpoint, model, disclosure, CA, IP and identity pins, zero inference", flush=True)


def terminal(t, cli, session):
    import fcntl
    import pty
    import re
    import struct
    import termios

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    proc = subprocess.Popen(cli + ["--worker", "alpha", "--provider", "gpu/fixture"],
                            env=dict(os.environ, TERM="xterm-256color"), stdin=slave, stdout=slave, stderr=slave)
    t.procs.append(proc)
    os.close(slave)
    output = bytearray()

    def visible():
        if select.select([master], [], [], 0.03)[0]:
            output.extend(os.read(master, 65536))
        text = re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]|\s", b"", output)
        return all(word in text for word in (session.encode(), b"viagpu", b"fixture-remote",
                                             b"prompt_only", b"billingari", b"usage", b"8192",
                                             b"savednotice", b"Entersend"))
    try:
        t.until(visible)
        os.write(master, b"\x11")
        assert proc.wait(timeout=4) == 0
    finally:
        os.close(master)


def stream(*deltas, finish="stop", done=True, gate=None):
    """Send separately framed SSE deltas, optionally withholding the terminator."""
    def respond(handler):
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.end_headers()

        def send(**frame):
            handler.wfile.write(("data: " + json.dumps(frame) + "\n\n").encode())

        for delta in deltas:
            send(choices=[dict(index=0, delta=delta, finish_reason=None)])
        if gate:
            assert gate.wait(timeout=5)
        send(choices=[dict(index=0, delta={}, finish_reason=finish)])
        send(choices=[], usage=dict(prompt_tokens=123, completion_tokens=17,
                                    prompt_tokens_details=dict(cached_tokens=5)))
        if done:
            handler.wfile.write(b"data: [DONE]\n\n")
    return respond


def inference(t, identity, start):
    device = "inference"
    node = t.root / device
    public, pin = identity(node)
    t.private(node / "invite", t.admin("enroll-provider", device, public, pin))
    secret = "SYNTHETIC-HTTPS-ONLY-ON-B"
    t.private(node / "secret.key", secret)
    issuer = t.gateway_pin
    ari = t.admin("account-id", "ari")
    sam = t.admin("account-id", "sam")
    vendor = t.root / "vendor-tls"
    t.admin("identity", t.IP, directory=vendor)
    endpoint = t.ThreadingHTTPServer((t.IP, 0), t.Provider)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(vendor / "identity.pem", vendor / "identity.key")
    endpoint.socket = tls.wrap_socket(endpoint.socket, server_side=True)
    threading.Thread(target=endpoint.serve_forever, daemon=True).start()
    try:
        # A distinct HTTP loopback server is also the redirect trap. Only
        # the explicitly selected HTTPS model may ever see this credential.
        loopback = f"http://127.0.0.1:{t.provider.server_port}/v1"
        origin = f"https://{t.IP}:{endpoint.server_port}"
        anchor = node / "vendor.pem"
        t.private(anchor, (vendor / "identity.pem").read_text())
        local = dict(model="private-local", destination="local", endpoint=loopback,
                     outbound="prompt_only", features=["usage"], context_tokens=4096,
                     limits=dict(reply_tokens=128, seconds=8))
        hosted = dict(model="team-workspace", destination="hosted", endpoint=origin + "/private-api/v1",
                      ca_file=str(anchor), secret_file=str(node / "secret.key"),
                      outbound="workspace", features=["read", "patch", "usage"], context_tokens=8192,
                      limits=dict(reply_tokens=256))
        live = os.getenv("SYMBIOTE_TEST_LLAMA") == "1"
        edit = dict(local, model="phase7", outbound="workspace", features=["patch", "usage"],
                    limits=dict(reply_tokens=256, seconds=90))
        if live:
            edit["endpoint"] = "http://127.0.0.1:8080/v1"
        profiles = dict(local=local, edit=edit, quick=dict(local, limits=dict(seconds=1)),
                        small=dict(local, context_tokens=20), vendor=hosted,
                        large=dict(local, context_tokens=65536, limits=dict(
                            reply_tokens=16384, run_tokens=65536, output_bytes=65536)))
        t.private(node / "profiles.json", profiles)
        t.private(node / "provider.json", dict(
            provider=device, enabled=True, gateway=f"{t.IP}:{t.ws}",
            profiles={name: dict(owner=None if name == "vendor" else ari, billing_owner="lab")
                      for name in profiles},
            grants=[dict(issuer=issuer, account=uid, profiles={name: ["lab"] for name in profiles})
                    for uid in [ari, sam]]))
        for actor in ("ari", "sam"):
            t.admin("grant-provider", device, actor)
            t.admin("grant", actor, "lab", "alpha", ",".join("model-inference/" + p for p in profiles))
        proc = start(node)
        before = len(t.requests)
        session = t.chat(t.ari, profile="inference/local")
        t.share(session, "contribute")
        t.submit(t.sam, session, status=403)
        small = t.chat(t.ari, profile="inference/small")
        t.submit(t.ari, small)
        assert t.collect(t.ari, small)[-1]["kind"]["reason"] == "paused"
        assert len(t.requests) == before

        release = threading.Event()
        pieces = [f"piece-{i} " for i in range(25)]
        t.replies.put(stream(*(dict(content=p) for p in pieces), gate=release))
        t.submit(t.ari, session, "Only conversation")
        # Require a durable, visible delta before the endpoint can finish.
        first = t.collect(t.second, session, stop="delta")
        assert first[-1]["kind"]["text"] == pieces[0]
        release.set()
        events = t.collect(t.ari, session)
        assert [e["kind"]["text"] for e in events if e["kind"]["type"] == "delta"] == pieces
        finish = events[-1]["kind"]
        assert finish["reason"] == "complete"
        usage = finish["usage"]
        assert (usage["model_calls"], usage["reported_input_tokens"], usage["reported_output_tokens"],
                usage["cached_input_tokens"]) == (1, 123, 17, 5)
        assert t.collect(t.second, session) == events
        assert len(t.requests) == before + 1
        t.replies.put("next")
        t.submit(t.ari, session, "Follow up")
        assert t.collect(t.ari, session, events[-1]["sequence"])[-1]["kind"]["reason"] == "complete"
        for body, auth in t.requests[before:]:
            assert body["model"] == "private-local" and 128 < body["max_tokens"] < 4096 and auth is None
            assert set(body) == {"messages", "model", "max_tokens", "stream", "stream_options"}
            assert all(m["role"] in ("system", "user") for m in body["messages"])
        assert "Only conversation" in body["messages"][1]["content"] and pieces[-1] in str(body)
        print("PASS  loopback proxy, live deltas across multiple windows, usage, bounded context and replay", flush=True)

        for name, expected in [("local", "cancelled"), ("quick", "paused")]:
            s = t.chat(t.ari, profile="inference/" + name)
            waiting = threading.Event()
            t.replies.put(waiting)
            t.submit(t.ari, s)
            assert waiting.wait(4)
            if name == "local":
                run = t.collect(t.ari, s, stop="user")[-1]["run"]
                t.command(t.second, "cancel", session=s, run=run)
            assert t.closed.get(timeout=3) == b""
            assert t.collect(t.ari, s)[-1]["kind"]["reason"] == expected
        assert len(t.requests) == before + 4
        print("PASS  client cancellation and profile deadline close outstanding HTTP calls", flush=True)

        # A model can have more context than the private frame allows.
        # Pause locally before spending another call or breaking the link.
        large = t.chat(t.ari, profile="inference/large")
        t.replies.put(stream(dict(content="x" * 32700), dict(content="y" * 32700)))
        t.submit(t.ari, large)
        previous = t.collect(t.ari, large)[-1]
        assert previous["kind"]["reason"] == "complete"
        t.submit(t.ari, large)
        limit = t.collect(t.ari, large, previous["sequence"])[-1]["kind"]
        assert limit["reason"] == "paused" and limit["usage"]["model_calls"] == 0
        assert len(t.requests) == before + 5 and proc.poll() is None

        def redirect(handler):
            handler.send_response(307)
            handler.send_header("Location", loopback + "/chat/completions")
            handler.end_headers()

        path = t.root / "alpha-src/proxy-example"
        path.write_text("original\n")
        t.service_files(path, 1000)
        patch = dict(path=path.name, before="original", after="approved")
        left = dict(tool_calls=[dict(index=0, id="one", type="function",
                                     function=dict(name="patch", arguments='{"path":"proxy-'))])
        right = dict(tool_calls=[dict(index=0, function=dict(
            arguments='example","before":"original","after":"approved"}'))])
        invalid = [
            ("local", t.ari, ("patch", patch)),
            ("vendor", t.sam, ("patch", patch)),
            ("vendor", t.ari, stream(left, right, finish="tool_calls", done=False)),
            ("vendor", t.ari, stream(dict(content="mixed"), left, right, finish="tool_calls")),
            ("vendor", t.ari, ("patch", dict(patch, approve=True))),
            ("vendor", t.ari, redirect),
            ("vendor", t.ari, stream(dict(content=secret[:10]), dict(content=secret[10:]))),
        ]
        for name, who, answer in invalid:
            n = len(t.requests)
            s = t.chat(who, profile="inference/" + name)
            t.replies.put(answer)
            t.submit(who, s)
            events = t.collect(who, s)
            assert events[-1]["kind"]["reason"] == "failed", events
            assert all(e["kind"]["type"] not in ("action", "tool_started", "tool_finished") for e in events)
            assert secret not in str(events) and len(t.requests) == n + 1
            if who == t.sam:
                assert "patch" not in str(t.requests[-1][0]["tools"])
        with sqlite3.connect(t.gateway / "shared.sqlite3") as db:
            assert not db.execute("SELECT 1 FROM calls").fetchone()
            assert not db.execute("SELECT 1 FROM approvals").fetchone()
        print("PASS  prompt-only tools, unauthorized patch, interrupted, mixed and malformed calls, redirect and key echo rejected", flush=True)

        import phase7_rehearsal
        phase7_rehearsal.edit(t, node, live)
        before = len(t.requests)
        s = t.chat(t.ari, profile="inference/vendor")
        t.replies.put(stream(left, right, finish="tool_calls"))
        t.submit(t.ari, s)
        approval = t.collect(t.ari, s, stop="approval")[-1]
        assert approval["action"] == dict(tool="patch", **patch)
        assert path.read_text() == "original\n" and len(t.requests) == before + 1
        t.decide(t.sam, approval, status=403)
        t.replies.put(stream(dict(content="done")))
        t.decide(t.second, approval)
        events = t.collect(t.ari, s)
        assert path.read_text() == "approved\n" and events[-1]["kind"]["reason"] == "complete"
        usage = events[-1]["kind"]["usage"]
        assert (usage["model_calls"], usage["reported_input_tokens"], usage["reported_output_tokens"],
                usage["cached_input_tokens"]) == (2, 246, 34, 10)
        assert secret not in str(events) and len(t.requests) == before + 2
        for body, auth in t.requests[before:]:
            assert auth == "Bearer " + secret and body["model"] == "team-workspace"
            assert 256 < body["max_tokens"] < 8192 and body["parallel_tool_calls"] is False
            assert {x["function"]["name"] for x in body["tools"]} == {"list", "read", "search", "patch", "edit_lines"}
            assert secret not in str(body) and issuer not in str(body) and ari not in str(body)
        assert json.loads(body["messages"][-1]["content"]) == {"result": "applied"}
        assert json.loads(body["messages"][-2]["tool_calls"][0]["function"]["arguments"]) == patch
        assert secret.encode() not in (t.gateway / "shared.sqlite3").read_bytes()
        phase7_rehearsal.interruptions(t, node, proc, start, secret, patch, s)
        print("PASS  recording HTTPS proxy, fragmented tool, exact review, one worker edit and two model calls", flush=True)
    finally:
        endpoint.shutdown()
        endpoint.server_close()
