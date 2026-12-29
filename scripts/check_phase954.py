"""Idle fleet check in one disposable Linux network namespace. JSONL on stdout."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import json
import math
import os
from pathlib import Path
import socket
import statistics
import subprocess
import tempfile
import time

from relay_fixture import Deployment, G, W, P, R, T, PRESENCE, RELAY_PORT, stop
from relay_traffic import Capture, DEFAULT_PRESENCE, difference


ROLES = {"agent": G, "worker": W, "provider": P}
DAY = 86400
LIMIT = 500_000


def emit(event, **fields):
    print(json.dumps(dict(event=event, **fields), sort_keys=True), flush=True)


def routes(fleet, ip):
    # Policy routing selects a distinct local source per unprivileged account,
    # including redials. No changes to the application's transport or IP logs.
    interfaces = json.loads(subprocess.check_output(["ip", "-j", "address", "show"]))
    links = [link for link in interfaces if "UP" in link.get("flags", ())]
    if ([link["ifname"] for link in links] != ["lo"] or ip != "100.64.0.42"
            or ip not in {addr["local"] for addr in links[0]["addr_info"]}):
        raise RuntimeError("Run only in the isolated check-phase954.sh namespace")
    lines = ["rule add priority 10000 lookup local", "rule del priority 0"]
    owners = {}
    for index, host in enumerate(fleet, 1):
        for number, (role, user) in enumerate(ROLES.items(), 1):
            uid = host.uid(user)
            addr = f"127.80.{index}.{number}"
            owners[socket.inet_aton(addr)] = index, role
            lines.extend([f"addr add {addr}/32 dev lo",
                          f"route add local {ip}/32 dev lo src {addr} table {uid}",
                          f"rule add priority {uid} uidrange {uid}-{uid} to {ip} table {uid}"])
    subprocess.run(["ip", "-batch", "-"], input="\n".join(lines) + "\n", text=True, check=True)
    return owners


class FleetCapture(Capture):
    def __init__(self, metrics, owners):
        super().__init__(RELAY_PORT, metrics)
        self.owners = owners

    def record(self, header, direction, size, payload, repeated):
        super().record(header, direction, size, payload, repeated)
        peer = header[12:16] if direction == "inbound" else header[16:20]
        owner = self.owners.get(peer)
        # Pairing and discovery use the terminal's unassigned source address.
        # Any such traffic during idle fails reconciliation below.
        self.counts[owner, direction] += size
        if direction == "inbound" and header[33] & 2:
            self.counts[owner, "syn"] += 1


def ready(host):
    desk, = host.t.discover(host.client)["workers"]
    assert desk["online"] and "desk/chat" in desk["profiles"]


def connect(host, vendor):
    t, links = host.t, host.links
    invite = host.configure()
    host.service(G, "serve", t.gateway, "--relay-only", links["agent"])
    terminal = links["terminal"]
    t.until(lambda: json.loads(host.admin(T, "relay-discover", terminal))["online"])
    host.service(T, "relay-client", terminal)
    t.until(lambda: (terminal / "client.sock").is_socket())
    t.gateway_socket = host.via
    host.client = t.pair(t.login("ari", t.Authenticator(), invite))
    host.enroll(vendor)
    host.service(W, "connect", host.worker, "--relay", links["worker"])
    host.service(P, "connect-provider", host.provider, "--relay", links["provider"])
    t.until(lambda: not (host.worker / "invite").exists() and not (host.provider / "invite").exists())
    ready(host)


def exercise(host):
    # Do not poll or retry after idle. Prove both roles can complete real
    # work via the relay, including an independently approved worker effect.
    t, who = host.t, host.client
    phase = "discovery"
    try:
        ready(host)
        phase = "open"
        session = t.chat(who, "desk", "desk/chat")
        phase = "proposal"
        started = time.monotonic()
        t.submit(who, session, "Replace original with changed once in example.")
        proposal = t.collect(who, session, stop="approval")[-1]
        delay = time.monotonic() - started
        assert delay < min(PRESENCE, 5)
        assert proposal["action"] == dict(tool="patch", path="example", before="original", after="changed")
        phase = "consent"
        t.decide(who, proposal)
        t.until(lambda: (host.worker / "consent.sock").exists())
        subprocess.run(t.as_uid(host.uid(W)) + [t.WORKER_BIN, "shared", "consent", host.worker],
                       input=b"YES\n", timeout=4, capture_output=True, check=True)
        phase = "result"
        result = t.collect(who, session)[-1]["kind"]
        assert result["reason"] == "complete" and result["usage"]["model_calls"] == 2
        assert (host.work / "example").read_text() == "changed\n"
        return dict(proposal_ms=round(1000 * delay), completed=True)
    except Exception as error:
        # Do not export commands, paths, credentials or response bodies.
        return dict(completed=False, failure=phase, error=type(error).__name__)


def distribution(values):
    ordered = sorted(values)
    return dict(median=statistics.median(ordered), p95=ordered[math.ceil(.95 * len(ordered)) - 1],
                maximum=ordered[-1])


def totals(inbound, outbound):
    return dict(inbound_ip=inbound, outbound_ip=outbound, combined_ip=inbound + outbound)


def summary(rows):
    return {key: distribution(row[key] for row in rows)
            for key in ("inbound_ip", "outbound_ip", "combined_ip")}


class Health:
    """Check local snapshots. No extra terminal requests during idle."""
    def __init__(self, fleet, start):
        self.fleet = fleet
        self.faults = set()
        self.samples = 0
        self.last_sample = start.when
        self.max_gap = 0
        self.probes = Counter()
        self.last_seen = {}
        self.initial = {}
        self.streams = start.streams.keys()
        self.observe(start)

    def observe(self, point):
        self.samples += 1
        self.max_gap = max(self.max_gap, point.when - self.last_sample)
        self.last_sample = point.when
        if self.max_gap > 5:
            self.faults.add("monitor gap")
        if point.sockets != len(self.fleet) * 3 or len(point.streams) != len(self.fleet) * 2:
            self.faults.add("missing connection")
        if point.streams.keys() != self.streams:
            self.faults.add("stream replacement")
        for index, host in enumerate(self.fleet, 1):
            if any(proc.poll() is not None for proc in host.t.procs):
                self.faults.add(f"{index} service exited")
            counters = json.loads((host.links["agent"] / "leases.json").read_text())
            if counters["starts"] or counters["renewals"]:
                self.faults.add(f"{index} active worker")
            for role in ("worker", "provider"):
                key = index, role
                if counters[role]["data_frames"]:
                    self.faults.add(f"{index} {role} data")
                frames = counters[role]["control_frames"]
                # Count only complete request/reply pairs since the boundary.
                self.initial.setdefault(key, frames)
                pairs = (frames - self.initial[key]) // 2
                previous = self.last_seen.setdefault(key, point.when)
                # Five seconds of grace and two seconds for publication/sampling.
                if point.when - previous > PRESENCE + 7:
                    self.faults.add(f"{index} {role} stale")
                if pairs > self.probes[key]:
                    self.last_seen[key] = point.when
                    self.probes[key] = pairs


def measure(meter, fleet, seconds):
    start = meter.boundary()
    health = Health(fleet, start)
    assert not health.faults, sorted(health.faults)
    emit("idle_start", utc=start.utc, gateways=len(fleet), sockets=start.sockets,
         streams=len(start.streams), seconds=seconds, presence_seconds=PRESENCE)
    next_log = start.when + 900
    while time.monotonic() < start.when + seconds:
        time.sleep(min(1, max(0, start.when + seconds - time.monotonic())))
        point = meter.snapshot()
        health.observe(point)
        if time.time() - meter.metrics.stat().st_mtime > 5:
            health.faults.add("stale relay metrics")
        if point.when >= next_log:
            emit("progress", utc=point.utc, seconds=round(point.when - start.when),
                 sockets=point.sockets, streams=len(point.streams), faults=sorted(health.faults),
                 reconnects=point.relay["connections"] - start.relay["connections"],
                 outbound_ip=point.wire["outbound_ip"] - start.wire["outbound_ip"])
            next_log += 900
    end = meter.boundary(start)
    health.observe(end)
    return start, end, health


def budget(gateways, seconds, elapsed, presence, peak, faults):
    # An abbreviated run cannot turn into exit evidence, even if the final
    # snapshot was delayed. Compare unrounded, observed IP bytes.
    if gateways != 100 or seconds != DAY or elapsed < DAY or presence != DEFAULT_PRESENCE:
        return None
    return not faults and peak < LIMIT


def report(start, end, health, work, seconds):
    elapsed = end.when - start.when
    wall_seconds = (datetime.fromisoformat(end.utc) - datetime.fromisoformat(start.utc)).total_seconds()
    wire = difference(end.wire, start.wire)
    relay = difference(end.relay, start.relay)
    faults = health.faults
    if abs(wall_seconds - elapsed) > 5:
        faults.add("wall and monotonic clock mismatch")
    rows = []
    for index, result in enumerate(work, 1):
        devices = {}
        for role in ROLES:
            owner = index, role
            device = totals(wire[owner, "inbound"], wire[owner, "outbound"])
            device["syns"] = wire[owner, "syn"]
            if not device["inbound_ip"] or not device["outbound_ip"]:
                faults.add(f"{index} {role} silent")
            if role != "agent":
                device["probe_pairs"] = health.probes[owner]
                if device["probe_pairs"] < max(1, int((elapsed - 2) / (PRESENCE + .1))):
                    faults.add(f"{index} {role} missing probes")
            devices[role] = device
        row = totals(sum(d["inbound_ip"] for d in devices.values()),
                     sum(d["outbound_ip"] for d in devices.values()))
        row.update(deployment=index, devices=devices, work=result)
        if not result["completed"]:
            faults.add(f"{index} failed work")
        rows.append(row)
    for d in ("inbound", "outbound"):
        assert sum(row[d + "_ip"] for row in rows) == wire[d + "_ip"], "unattributed traffic"
    if relay["discovery_queries"] or relay["disconnects"] or relay["connections"] or relay["setup_bytes"]:
        faults.add("unexpected discovery or connection change")
    if not relay["disconnects"]:
        for d in ("inbound", "outbound"):
            key = d + "_bytes"
            assert sum(end.streams[k][key] - v[key] for k, v in start.streams.items()) == relay["relayed_" + key]
    peak = max(row["outbound_ip"] for row in rows)
    passed = budget(len(rows), seconds, elapsed, PRESENCE, peak, faults)
    if passed is False and peak >= LIMIT:
        faults.add("egress limit")
    for row in rows:
        emit("deployment", **row)
    emit("summary", topology="Linux/lo IPv4, one private relay", gateways=len(rows),
         start_utc=start.utc, end_utc=end.utc, seconds=round(elapsed, 3), presence_seconds=PRESENCE,
         wall_seconds=round(wall_seconds, 3), samples=health.samples, max_sample_gap=round(health.max_gap, 3),
         sockets_start=start.sockets, sockets_end=end.sockets, relay=relay,
         wire=dict({k: n for k, n in wire.items() if isinstance(k, str)},
                   combined_ip=wire["inbound_ip"] + wire["outbound_ip"]),
         inbound_unread=end.gap("inbound") - start.gap("inbound"),
         deployments=summary(rows), devices={role: summary([r["devices"][role] for r in rows]) for role in ROLES},
         completed=sum(r["completed"] for r in work), faults=sorted(faults),
         proposal_ms=distribution(r["proposal_ms"] for r in work if r["completed"])
         if any(r["completed"] for r in work) else None,
         idle_budget_passed=passed)
    return not faults and (seconds < DAY or len(rows) < 100 or passed is True)


def run(root, count, seconds):
    root.chmod(0o711)
    fleet = [Deployment(root / str(i), offset=10 * i) for i in range(count)]
    first = fleet[0]
    owners = routes(fleet, first.t.IP)
    relay = first.directory("relay", R)
    pin = first.admin(R, "relay-init", relay)
    address = f"{first.t.IP}:{RELAY_PORT}"
    # Register before starting the shared relay, so all admissions see the
    # same membership and no registry writes occur during measurement.
    for host in fleet:
        host.register(relay, address, pin)
    try:
        vendor = first.start_vendor()
        metrics = relay / "metrics.json"
        with FleetCapture(metrics, owners) as meter:
            first.service(R, "relay-serve", relay, address)
            first.t.until(metrics.exists)
            with ThreadPoolExecutor(max_workers=5) as pool:
                list(pool.map(lambda host: connect(host, vendor), fleet))
            start, end, health = measure(meter, fleet, seconds)
        with ThreadPoolExecutor(max_workers=5) as pool:
            work = list(pool.map(exercise, fleet))
        return report(start, end, health, work, seconds)
    finally:
        for host in reversed(fleet):
            for proc in reversed(host.t.procs):
                stop(proc)


if __name__ == "__main__":
    os.umask(0o077)
    count = int(os.environ.get("SYMBIOTE_SOAK_GATEWAYS", "100"))
    seconds = int(os.environ.get("SYMBIOTE_SOAK_SECONDS", DAY))
    if not __debug__ or not 1 <= count <= 100 or not PRESENCE <= seconds <= DAY:
        raise ValueError("Use 1–100 gateways and at least one probe interval, up to one day")
    try:
        with tempfile.TemporaryDirectory() as tmp:
            if not run(Path(tmp), count, seconds):
                raise SystemExit(1)
    except Exception as error:
        emit("aborted", error=type(error).__name__)
        raise
