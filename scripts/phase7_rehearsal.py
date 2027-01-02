"""Extra Phase 7 cases for the isolated Linux harness. All identities are disposable."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import importlib.util
import json
import os
import pty
import re
import select
import shutil
import socket
import ssl
import struct
import subprocess
import termios
import threading
import uuid


def ledger(node, profile):
    return [json.loads(line) for day in (node / "usage" / profile).glob("*.jsonl")
            for line in day.read_text().splitlines()]


def race(t, identity, start):
    # Load a second gateway fixture with its own passkeys, account namespace,
    # clients and workers. Only B and the recording HTTP endpoint are shared.
    spec = importlib.util.spec_from_file_location("west", t.__file__)
    west = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(west)
    west.root = t.root / "west-gateway"
    west.root.mkdir()
    west.root.chmod(0o711)
    west.gateway = west.root / "gateway"
    west.procs, west.provider = t.procs, t.provider
    west.setup()
    assert west.gateway_pin != t.gateway_pin
    node = t.root / "metered"
    grants = []
    for host, link in [(t, node), (west, node / "hosts/west")]:
        public, pin = identity(link)
        shutil.copy(host.gateway / "identity.pem", link / "gateway.pem")
        t.private(link / "invite", host.admin("enroll-provider", "metered", public, pin))
        host.admin("grant-provider", "metered", "ari")
        host.admin("grant", "ari", "lab", "alpha", "model-metered/team")
        grants.append(dict(issuer=host.gateway_pin, account=host.admin("account-id", "ari"),
                           profiles=dict(team=["lab"])))
    t.private(node / "provider.json", dict(
        enabled=True, provider="metered", gateway=f"{t.IP}:{t.ws}", hosts=dict(west=f"{t.IP}:{west.ws}"),
        profiles=dict(team=dict(owner=None, billing_owner="lab", quota=dict(daily_calls=1, concurrent=2))),
        grants=grants))
    t.private(node / "profiles.json", dict(team=dict(
        model="shared", endpoint=f"http://127.0.0.1:{t.provider.server_port}/v1",
        destination="local", features=[], outbound="prompt_only", context_tokens=4096)))
    peers = [start(node), start(node, "west")]
    before = len(t.requests)
    barrier = threading.Barrier(2)

    def attempt(host):
        session = host.chat(host.ari, profile="metered/team")
        request = str(uuid.uuid4())
        barrier.wait(timeout=5)
        host.submit(host.ari, session, "quota probe", request=request)
        events = host.collect(host.second, session)
        assert host.submit(host.ari, session, "quota probe", request=request)["type"] == "duplicate"
        finish = events[-1]["kind"]
        if finish["reason"] == "paused":
            assert "Provider quota exhausted" in str(events)
            assert finish["usage"]["model_calls"] == 0
        return finish["reason"]

    t.replies.put("one admission")
    with ThreadPoolExecutor(2) as pool:
        assert sorted(pool.map(attempt, [t, west])) == ["complete", "paused"]
    assert len(t.requests) == before + 1
    assert [r["state"] for r in ledger(node, "team")] == ["reserved", "settled"]
    for host, peer in zip([t, west], peers):
        host.admin("unpair-provider", "metered")
        assert peer.wait(timeout=4) != 0
    print("PASS  two independent gateways, final allowance, duplicate submissions and one dispatch", flush=True)
    import check_phase8
    check_phase8.hosts(t, west)


@contextmanager
def monitored_worker(t, name, profile):
    """Observe the actual A-to-C WebSocket bytes between two fixture-only TLS sessions."""
    node = t.root / name
    frames = bytearray()
    with socket.create_server((t.IP, 0)) as listener:
        listener.settimeout(5)
        worker = t.make_node(name, gateway_port=listener.getsockname()[1])
        t.admin("grant", "ari", "lab", name,
                "member,discover,read,history,output,patch,approve,model-inference/" + profile)
        server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server.load_cert_chain(t.gateway / "identity.pem", t.gateway / "identity.key")
        server.load_verify_locations(node / "identity.pem")
        server.verify_mode = ssl.CERT_REQUIRED
        client = ssl.create_default_context(cafile=str(t.gateway / "identity.pem"))
        client.load_cert_chain(node / "identity.pem", node / "identity.key")

        def relay():
            raw, _ = listener.accept()
            with server.wrap_socket(raw, server_side=True) as downstream, client.wrap_socket(
                    socket.create_connection((t.IP, t.ws), 5), server_hostname=t.IP) as upstream:
                while worker.poll() is None:
                    for peer in select.select([downstream, upstream], [], [], .1)[0]:
                        data = peer.recv(65536)
                        if not data:
                            return
                        if peer is upstream:
                            frames.extend(data)
                            downstream.sendall(data)
                        else:
                            upstream.sendall(data)

        with ThreadPoolExecutor(1) as pool:
            result = pool.submit(relay)
            try:
                t.until(lambda: t.online(t.ari, name))
                yield frames
            finally:
                worker.kill()
                worker.wait()
                t.admin("unpair", name)
                try:
                    result.result(timeout=6)
                except (ConnectionResetError, BrokenPipeError, ssl.SSLEOFError):
                    pass


def edit(t, node, live):
    # This trigger is intentionally exact. Never approve a different action
    # even if an optional real loopback model answers unexpectedly.
    action = dict(tool="patch", path="example", before="original", after="changed")
    before = len(t.requests)
    name = "offline-edit"
    with monitored_worker(t, name, "edit") as frames:
        session = t.chat(t.ari, name, "inference/edit")
        if not live:
            t.replies.put(("patch", {k: v for k, v in action.items() if k != "tool"}))
            t.replies.put("done")
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 120, 0, 0))
        proc = subprocess.Popen([t.TUI, "shared", "--client", t.root / "discovery-client.json",
                                 "--session", session], stdin=slave, stdout=slave, stderr=slave,
                                env=dict(os.environ, TERM="xterm-256color"))
        t.procs.append(proc)
        os.close(slave)
        output = bytearray()

        def visible(word):
            if select.select([master], [], [], .03)[0]:
                output.extend(os.read(master, 65536))
            return word in re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]|\s", b"", output)

        try:
            t.until(lambda: visible(b"Ready"))
            os.write(master, b'Call patch once with path "example", before "original", after "changed". '
                             b'After the tool succeeds reply only DONE.\r')
            t.until(lambda: visible(b"REVIEWACTION"), seconds=95 if live else 6)
            approval = t.collect(t.second, session, stop="approval")[-1]
            path = t.root / (name + "-src/example")
            assert approval["action"] == action and path.read_text() == "original\n"
            os.write(master, b"\x19")  # Ctrl+Y in the paired terminal.
            events = t.collect(t.ari, session)
            assert events[-1]["kind"]["reason"] == "complete"
            assert events[-1]["kind"]["usage"]["model_calls"] == 2
            assert path.read_text() == "changed\n"
            assert t.collect(t.second, session) == events
            assert len(t.requests) == before + (0 if live else 2)
            assert t.admin("outcomes").count(approval["call"] + " " + name + " applied") == 1
            assert frames.count(b'"op":"execute"') == 1
            assert [r["state"] for r in ledger(node, "edit")] == ["reserved", "settled"] * 2
            os.write(master, b"\x11")
            assert proc.wait(timeout=5) == 0
        finally:
            os.close(master)
    print("PASS  paired terminal, two loopback calls, exact edit and one outcome",
          "(llama.cpp)" if live else "(scripted endpoint)", flush=True)


def interruptions(t, node, proc, start, secret, patch, prior):
    device = "inference"
    local = "inference/local"
    vendor = "inference/vendor"
    path = t.root / "alpha-src" / patch["path"]
    reverted = dict(patch, before="approved", after="unexpected")
    before = len(t.requests)
    prior_events = t.collect(t.second, prior)
    rotated = "ROTATED-SYNTHETIC-ON-B"
    key = node / "new.key"
    t.private(key, rotated)
    t.service_files(key, 1002)
    key.replace(node / "secret.key")
    # Same live connection and pin, new credential. Exercise denial and
    # inspect the review and execution frames sent to a fresh real worker.
    with monitored_worker(t, "vendor-edit", "vendor") as frames:
        action = t.propose(t.ari, "vendor-edit", profile=vendor)
        t.decide(t.ari, action, False)
        assert t.collect(t.ari, action["session"])[-1]["kind"]["reason"] == "paused"
        assert len(t.requests) == before + 1 and b'"op":"execute"' not in frames
        action = t.propose(t.ari, "vendor-edit", profile=vendor)
        t.replies.put("done")
        t.decide(t.second, action)
        events = t.collect(t.ari, action["session"])
        assert events[-1]["kind"]["reason"] == "complete"
        assert (t.root / "vendor-edit-src/example").read_text() == "changed\n"
        assert t.admin("outcomes").count(action["call"] + " vendor-edit applied") == 1
        assert frames.count(b'"op":"review"') == 2 and frames.count(b'"op":"execute"') == 1
        assert len(t.requests) == before + 3
        assert all(auth == "Bearer " + rotated for _, auth in t.requests[before:])
        assert all(key.encode() not in frames and key not in str(events) for key in (secret, rotated))

    before = len(t.requests)
    errors = []
    # Lose B during an incomplete stream, with a second call still queued.
    def partial(handler):
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.end_headers()
        handler.wfile.write(b'data: {"choices":[{"index":0,"delta":{"content":"partial"}}]}\n\n')
        handler.connection.settimeout(5)
        t.closed.put(handler.connection.recv(1))

    t.replies.put(partial)
    running, queued = [t.chat(t.ari, profile=local) for _ in range(2)]
    t.submit(t.ari, running)
    assert t.collect(t.ari, running, stop="delta")[-1]["kind"]["text"] == "partial"
    t.submit(t.ari, queued)
    assert "Queued for inference" in str(t.collect(t.ari, queued, stop="notice"))
    proc.kill()
    proc.wait()
    errors.append(proc.stderr.read())
    assert t.closed.get(timeout=4) == b""
    for session, message in [(running, "Inference interrupted"), (queued, "Provider unavailable")]:
        events = t.collect(t.second, session)
        assert message in str(events)
        assert events[-1]["kind"]["reason"] == "interrupted"
        assert events[-1]["kind"]["usage"]["model_calls"] == int(session == running)
        assert not any(e["kind"]["type"] == "action" for e in events)
        assert t.collect(t.ari, session) == events
        assert t.http("/v1/sync?session=" + session, who=t.ari)["provider_status"] == "unavailable"
        t.submit(t.ari, session, status=403)
    assert len(t.requests) == before + 1
    entries = ledger(node, "local")
    assert entries[-1]["state"] == "reserved"  # No final usage after SIGKILL.
    proc = start(node)
    assert t.collect(t.second, prior) == prior_events

    approval = t.propose(t.ari, tool=("patch", reverted), profile=vendor)
    proc.kill()
    proc.wait()
    errors.append(proc.stderr.read())
    events = t.collect(t.ari, approval["session"])
    assert "Provider unavailable" in str(events)
    assert path.read_text() == "approved\n"
    t.http("/v1/pending?session=" + approval["session"], who=t.ari, status=403)
    proc = start(node)
    t.decide(t.second, approval, status=403)
    assert t.collect(t.second, approval["session"]) == events
    assert len(t.requests) == before + 2

    pending = threading.Event()
    t.replies.put(pending)
    s = t.chat(t.ari, profile=local)
    t.submit(t.ari, s)
    assert pending.wait(4)
    t.admin("revoke-provider", device, "ari")
    assert proc.wait(timeout=4) != 0
    assert t.closed.get(timeout=4) == b""
    assert "Provider access revoked" in str(t.collect(t.ari, s))
    assert t.http("/v1/sync?session=" + s, who=t.ari)["provider_status"] == "revoked"
    t.submit(t.ari, s, status=403)
    t.submit(t.sam, s, status=403)
    assert len(t.requests) == before + 3
    t.admin("unpair-provider", device)
    assert t.collect(t.second, prior) == prior_events
    # Rollback is a fresh, explicit selection and makes no automatic calls.
    assert t.chat(t.ari, profile="fixture") != prior
    assert len(t.requests) == before + 3 and path.read_text() == "approved\n"
    errors.extend([proc.stderr.read(), (t.root / "services.log").read_text()])
    assert all(k not in str(errors) for k in (secret, rotated))
    for directory in (t.gateway, t.root / "alpha", t.root / "vendor-edit", node / "usage"):
        for file in directory.rglob("*"):
            if file.is_file():
                data = file.read_bytes()
                assert all(k.encode() not in data for k in (secret, rotated))
    assert "Only conversation" not in str(ledger(node, "local"))
    print("PASS  key rotation, frame and storage scans, queued loss, stream loss, review loss, revocation and rollback", flush=True)


def reconcile(t, personal, identity, start):
    node = t.root / "recovery"
    public, pin = identity(node)
    t.private(node / "invite", t.admin("enroll-provider", "recovery", public, pin))
    t.admin("grant-provider", "recovery", "ari")
    t.admin("grant", "ari", "personal", "beta", "model-recovery/chat")
    uid = t.admin("account-id", "ari")
    t.private(node / "provider.json", dict(
        enabled=True, provider="recovery", gateway=f"{t.IP}:{t.ws}",
        profiles=dict(chat=dict(owner=uid, billing_owner="ari")),
        grants=[dict(issuer=t.gateway_pin, account=uid, profiles=dict(chat=["personal"]))]))
    t.private(node / "profiles.json", dict(chat=dict(model="recovery", destination="local",
              endpoint=f"http://127.0.0.1:{t.provider.server_port}/v1",
              outbound="workspace", features=["patch"], context_tokens=4096)))
    proc = start(node)
    t.interrupt(personal, "recovery/chat")
    assert proc.wait(timeout=4) != 0
    assert len(ledger(node, "chat")) == 4
