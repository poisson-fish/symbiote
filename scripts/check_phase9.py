"""Forced relay with no gateway TCP listeners. Disposable Linux namespace only."""
import json
import os
from pathlib import Path
import select
import signal
import socket
import subprocess
import tempfile
import time
import uuid

from check_phase8 import cli, terminal
from phase7_rehearsal import ledger
from relay_fixture import Deployment, G, W, P, R, T, PRESENCE, RELAY_PORT, stop, write


def test(deployment, traffic=None):
    root, t = deployment.root, deployment.t
    direct = t.gateway_socket
    g, w, p, work = t.gateway, deployment.worker, deployment.provider, deployment.work
    r = deployment.directory("relay", R)
    address = f"127.0.0.1:{RELAY_PORT}"
    admin, service, public = deployment.admin, deployment.service, deployment.public
    relay_pin = admin(R, "relay-init", r)
    deployment.register(r, address, relay_pin, unknown=True)
    links, pins = deployment.links, deployment.pins
    a, c = links["agent"], links["terminal"]
    admin(G, "relay-allow", a, "client", public(c), pins["worker"], success=False)
    admin(G, "relay-allow", a, "peer", public(c), pins["terminal"], success=False)
    assert pins["unknown"] not in admin(G, "relay-list", a)
    coord = service(R, "relay-serve", r, address)
    t.until(lambda: (r / "metrics.json").exists())
    discover = lambda: json.loads(admin(T, "relay-discover", c))
    assert discover() == dict(agent=pins["agent"], online=False)
    invite = deployment.configure()
    tls = root / "tls"
    metrics = lambda: json.loads((r / "metrics.json").read_text())
    leases = lambda: json.loads((a / "leases.json").read_text())
    if traffic:
        traffic.begin()
    agent = service(G, "serve", g, "--relay-only", a)
    if traffic:
        t.until(lambda: metrics()["registrations"] == 1)
        setup = traffic.finish("agent_setup", 1)
        assert setup["relay"]["connections"] == 1
        standby = traffic.finish("standby", 1, hold=traffic.seconds)
        assert not standby["relay"]["traffic_bytes"]
    t.until(lambda: discover()["online"])
    for port in [t.https, t.ws]:
        with socket.socket() as check:
            assert check.connect_ex((t.IP, port)) != 0
    for link in [links["unknown"], c]:
        service(T, "relay-client", link)
        t.until(lambda: (link / "client.sock").is_socket())

    t.gateway_socket = deployment.via
    cookie = t.login("ari", t.Authenticator(), invite)
    paired = c / "paired.json"
    pair = subprocess.Popen(t.as_uid(T) + [t.TUI, "pair", "--client", paired, "--origin", t.ORIGIN,
                            "--ip", t.IP, "--label", "laptop", "--segment", "lab", "--ca", public(tls),
                            "--relay-socket", c / "client.sock"], stdout=subprocess.PIPE, text=True)
    t.procs.append(pair)
    assert select.select([pair.stdout], [], [], 6)[0]
    code = pair.stdout.readline().split()[-1]
    t.auth("confirm", cookie, code=code)
    assert pair.wait(timeout=6) == 0
    who = json.loads(paired.read_text())
    backup = t.pair(cookie)
    # Even a valid paired credential cannot turn a coordinator registration
    # into a gateway-authorized link. No direct fallback is possible.
    other = links["unknown"] / "paired.json"
    write(other, dict(who, relay_socket=str(other.parent / "client.sock")))
    shared = t.as_uid(T) + [t.TUI, "shared", "--client"]
    cli(shared + [other, "--list"], False)
    assert json.loads(cli(shared + [paired, "--list"]))["actor"] == "ari"
    print("PASS  outbound only, scoped discovery, paired CLI and rejection of operator-added device", flush=True)

    vendor = deployment.start_vendor()
    secrets = [invite, who["token"], backup["token"], *deployment.enroll(vendor)]
    if traffic:
        traffic.begin()
    worker_proc = service(W, "connect", w, "--relay", links["worker"])
    if traffic:
        t.until(lambda: not (w / "invite").exists())
        traffic.finish("worker_setup", 2)
        traffic.finish("worker_idle", 2, hold=traffic.seconds)
    provider_proc = service(P, "connect-provider", p, "--relay", links["provider"])
    if traffic:
        t.until(lambda: not (p / "invite").exists())
        traffic.finish("provider_setup", 3)
        traffic.finish("connected_idle", 3, hold=traffic.seconds)
    else:
        t.until(lambda: not (w / "invite").exists() and not (p / "invite").exists())
    # Both roles must be visible on the very first lookup after quiet.
    desk, = t.discover(who)["workers"]
    assert desk["online"] and "desk/chat" in desk["profiles"]
    t.until(lambda: (a / "leases.json").exists())
    assert leases()["starts"] == leases()["renewals"] == 0
    if traffic:
        traffic.begin()
    marker = "private-" + uuid.uuid4().hex
    terminal(t, shared + [paired, "--worker", "desk", "--provider", "desk/chat", "--new"], t.ORIGIN, "chatviadesk")
    item, = t.http("/v1/sessions", who=who)["sessions"]
    session = item["session"]
    started = time.monotonic()
    t.submit(who, session, marker + " Replace original with changed once in example.")
    proposal = t.collect(who, session, stop="approval")[-1]
    latency = time.monotonic() - started
    assert latency < PRESENCE, "waited for another idle probe"
    print(f"PASS  both roles ready, request to reviewed proposal in {latency:.3f} s", flush=True)
    assert proposal["action"] == dict(tool="patch", path="example", before="original", after="changed")
    t.decide(who, proposal)
    # Hold the local veto long enough to exercise the renewable execution
    # lease independently of idle socket probes, then approve the same edit.
    t.until(lambda: (w / "consent.sock").exists() and leases()["renewals"] > 0)
    if traffic:
        edit = traffic.finish("request_and_review", 3)
        assert edit["agent"]["worker_data_bytes"] and edit["agent"]["provider_data_bytes"]
        traffic.finish("active_control", 3, hold=3)
    review = subprocess.check_output(t.as_uid(W) + [t.WORKER_BIN, "shared", "consent", w], input=b"YES\n", timeout=4)
    assert b"original" in review and b"changed" in review
    history = t.collect(who, session)
    finish = history[-1]["kind"]
    assert finish["reason"] == "complete" and finish["usage"]["model_calls"] == 2
    terminal(t, shared + [paired, "--session", session], session, "Done", "chatviadesk")
    assert t.collect(who, session) == history
    assert (work / "example").read_text() == "changed\n"
    assert admin(G, "outcomes", g).count("desk applied") == 1
    assert (root / "vendor.log").read_text().splitlines()[1:] == [
        "Authenticated request 1 patch proposal", "Authenticated request 2 applied result"]
    t.until(lambda: leases()["starts"] >= 2)
    if traffic:
        edit = traffic.finish("apply_and_replay", 3)
        assert edit["agent"]["worker_data_bytes"] and edit["agent"]["provider_data_bytes"]
    print("PASS  forced relay, two authenticated calls, one approved edit, exact replay", flush=True)

    admin(G, "relay-revoke", a, pins["worker"])
    t.until(lambda: not t.online(who, "desk"))
    time.sleep(1.2)
    assert not t.online(who, "desk") and worker_proc.poll() is None
    stop(worker_proc)
    admin(G, "relay-allow", a, "peer", public(links["worker"]), pins["worker"])
    # Let the last sample settle. Reconnect just the worker, with no
    # discovery or HTTPS polling during the measurement window.
    time.sleep(1.5)
    if traffic:
        traffic.begin()
    before = metrics()
    worker_proc = service(W, "connect", w, "--relay", links["worker"])
    t.until(lambda: metrics()["circuits"] > before["circuits"])
    after = metrics()
    assert before["registrations"] == after["registrations"] == 1
    assert after["circuits"] == before["circuits"] + 1
    assert after["setup_bytes"] > before["setup_bytes"]
    assert after["traffic_bytes"] >= after["relayed_bytes"] > 0
    if traffic:
        reconnect = traffic.finish("worker_reconnect", 3)
        assert reconnect["relay"]["connections"] == 1 and reconnect["relay"]["circuits"] == 1
    assert t.online(who, "desk")
    print("Relay sample", after, "agent worker counts", leases(),
          "worker reconnect setup bytes", after["setup_bytes"] - before["setup_bytes"], flush=True)
    if PRESENCE == 5:
        # Freeze the peer without closing TCP. The other links keep probing.
        # Do not poll discovery while the worker's presence goes stale.
        worker_proc.send_signal(signal.SIGSTOP)
        try:
            time.sleep(PRESENCE + 6)
            assert not t.online(who, "desk")
            assert "desk/chat" in t.discover(who)["workers"][0]["profiles"]
            assert metrics()["registrations"] == 1
            assert provider_proc.poll() is None
        finally:
            worker_proc.send_signal(signal.SIGCONT)
        t.until(lambda: t.online(who, "desk"))
        assert admin(G, "outcomes", g).count("desk applied") == 1
        assert len((root / "vendor.log").read_text().splitlines()) == 3
        print("PASS  silent worker loss, stale presence removed, automatic reconnect without replay", flush=True)
    # A second, independently approved edit is left waiting at local consent.
    # Keep a connected terminal idle and cancel another session's inference
    # over the same agent connection while the lease is being renewed.
    write(work / "example", "original\n")
    pending = t.chat(who, "desk", "desk/chat")
    t.submit(who, pending)
    action = t.collect(who, pending, stop="approval")[-1]
    assert action["action"] == proposal["action"]
    t.decide(who, action)
    t.until(lambda: (w / "consent.sock").exists())

    def partial():
        (vendor / "hold-next").touch()
        chat = t.chat(who, "desk", "desk/chat")
        t.submit(who, chat)
        event = t.collect(who, chat, stop="delta")[-1]
        assert event["kind"]["text"] == "partial"
        return chat, event["run"]

    with t.context.wrap_socket(deployment.via(), server_hostname=t.HOST) as stalled:
        renewals = leases()["renewals"]
        cancelled, run = partial()
        t.until(lambda: len(metrics()["streams"]) == 3 and leases()["renewals"] > renewals)
        assert metrics()["registrations"] == 1
        t.command(who, "cancel", session=cancelled, run=run)
        assert t.collect(who, cancelled)[-1]["kind"]["reason"] == "cancelled"
        t.until(lambda: "Closed partial 4" in (root / "vendor.log").read_text())
        t.until(lambda: len(ledger(p, "chat")) == 8)
        assert (w / "consent.sock").exists() and t.online(who, "desk")
        # The idle stream is still usable after cancellation on its sibling.
        stalled.sendall(b"GET /v1/discover HTTP/1.1\r\nHost: symbiote.test\r\nConnection: close\r\n\r\n")
        with stalled.makefile("rb") as response:
            assert response.readline().startswith(b"HTTP/1.1 401 ")
    print("PASS  simultaneous terminal, lease and inference, independent cancellation", flush=True)

    interrupted, _ = partial()
    # Drop the shared connection after the worker commits but before its
    # answer can reach the agent. The vendor has already started streaming.
    coord.send_signal(signal.SIGSTOP)
    try:
        t.until(lambda: "State:\tT" in Path(f"/proc/{coord.pid}/status").read_text())
        subprocess.run(t.as_uid(W) + [t.WORKER_BIN, "shared", "consent", w], input=b"YES\n",
                       capture_output=True, check=True, timeout=2)
        t.until((w / "journal" / (action["call"] + ".done")).exists, seconds=2)
    finally:
        coord.kill()
        coord.wait(timeout=4)
    assert (work / "example").read_text() == "changed\n"
    assert provider_proc.wait(timeout=5) != 0
    t.until(lambda: action["call"] + " desk unknown" in admin(G, "outcomes", g))
    t.until(lambda: "Closed partial 5" in (root / "vendor.log").read_text())
    restarted = (r / "metrics.json").stat().st_mtime_ns
    coord = service(R, "relay-serve", r, address)
    t.until(lambda: (r / "metrics.json").stat().st_mtime_ns > restarted)
    t.until(lambda: discover()["online"], seconds=12)
    t.until(lambda: t.online(who, "desk"), seconds=12)
    provider_proc = service(P, "connect-provider", p, "--relay", links["provider"])
    t.until(lambda: "desk/chat" in t.discover(who)["workers"][0]["profiles"])
    t.until(lambda: action["call"] + " desk applied" in admin(G, "outcomes", g))
    lost = t.collect(who, interrupted)
    assert lost[-1]["kind"]["reason"] == "interrupted" and "Inference interrupted" in str(lost)
    assert t.collect(who, interrupted) == lost and t.collect(who, session) == history
    assert t.collect(who, pending)[-1]["kind"]["reason"] in ("failed", "interrupted")
    assert admin(G, "outcomes", g).count("desk applied") == 2
    assert len(list((w / "journal").glob("*.done"))) == 2
    entries = ledger(p, "chat")
    assert sum(e["state"] == "reserved" for e in entries) == 5
    assert entries[-1]["state"] == "reserved" or entries[-1]["uncertain"]
    assert (root / "vendor.log").read_text().count("Authenticated request") == 5
    print("PASS  shared connection lost, journal reconciled, uncertain inference and no retries", flush=True)

    admin(R, "relay-revoke", r, pins["provider"])
    assert provider_proc.wait(timeout=4) != 0
    admin(P, "relay-discover", links["provider"], success=False)
    admin(G, "relay-revoke", a, pins["terminal"])
    time.sleep(.5)
    cli(shared + [paired, "--list"], False)
    # Retire the paired bearer as well, including on the private path.
    clients = admin(G, "clients", g).splitlines()
    laptop, = [line.split()[0] for line in clients if " laptop " in line]
    admin(G, "revoke-client", g, laptop)
    assert coord.poll() is None and agent.poll() is None
    disconnects = (root / "services").read_bytes().count(b"Worker disconnected")
    stop(coord)
    # An outage must reach the worker's existing live stream, even while
    # the gateway stays up. Its next attempt remains on the relay route.
    t.until(lambda: (root / "services").read_bytes().count(b"Worker disconnected") > disconnects)
    stop(worker_proc)
    stop(agent)
    secrets.extend([marker, session, "original", '"after":"changed"', "desk/chat", "Bearer ", "approval"])
    for path in [root / "coord.log", root / "services", a / "leases.json", *r.rglob("*")]:
        if path.is_file():
            data = path.read_bytes()
            assert all(value.encode() not in data for value in secrets), path.name
    print("PASS  live customer and registry revocation, reapproval, no payloads in relay state or logs", flush=True)

    # Start independently configured private listeners with coordination down.
    t.gateway_socket = direct
    service(G, "serve", g, "--relay", a)
    service(W, "connect", w)

    def up():
        try:
            return t.online(backup, "desk")
        except OSError:
            return False
    t.until(up)
    cli(shared + [paired, "--list"], False)
    t.discover(who, status=401)
    fresh = t.chat(backup, "desk", "mock")
    t.submit(backup, fresh)
    assert t.collect(backup, fresh)[-1]["kind"]["reason"] == "complete"
    subprocess.run(["python3", "/checks/check-demo.py", t.TUI], check=True, timeout=35)
    print("PASS  coordination down, relay fails closed, independent private and standalone runs", flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp:
        deployment = Deployment(Path(tmp))
        try:
            seconds = int(os.environ.get("SYMBIOTE_RELAY_SAMPLE_SECONDS", "0"))
            root = Path(tmp)
            if seconds:
                from relay_traffic import Baseline
                with Baseline(seconds, RELAY_PORT, root / "relay/metrics.json", root / "link-agent/leases.json", PRESENCE) as traffic:
                    test(deployment, traffic)
            else:
                test(deployment)
        finally:
            for proc in reversed(deployment.t.procs):
                stop(proc)
