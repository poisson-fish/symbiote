"""Header-only accounting for the isolated Linux Phase 9 rehearsal."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import socket
import struct
import threading
import time


DEFAULT_PRESENCE = 240

# Linux packet(7). SOCK_DGRAM starts at the IP header, without link framing.
ETH_P_IP, SOL_PACKET, PACKET_STATISTICS = 0x0800, 263, 6


def packet(header, kind, port, next_seq):
    # Loopback can expose both the outgoing copy and the local delivery.
    if kind != socket.PACKET_HOST or header[9] != socket.IPPROTO_TCP:
        return None
    # Only the fixture's ordinary, unfragmented IPv4 TCP sockets are supported.
    # Reject other layouts instead of guessing offsets or reading past byte 40.
    assert header[0] == 0x45 and not int.from_bytes(header[6:8], "big") & 0x3fff
    src, dst, seq = struct.unpack_from("!HHI", header, 20)
    if port not in (src, dst):
        return None
    size = int.from_bytes(header[2:4], "big")
    tcp_header = (header[32] >> 4) * 4
    assert 20 <= tcp_header <= size - 20
    payload = size - 20 - tcp_header
    # A retransmission is real IP traffic but the application reads those
    # bytes only once. This fixture has in-order, loopback-only delivery.
    key = bytes(header[12:20]), src, dst
    if header[33] & 2:  # SYN
        seq = (seq + 1) % 2**32
        next_seq[key] = seq
    repeated = 0
    if payload:
        overlap = (next_seq[key] - seq) % 2**32
        assert overlap < 2**31, "gap in loopback TCP sequence"
        repeated = min(overlap, payload)
        next_seq[key] = (next_seq[key] + payload - repeated) % 2**32
    return ("outbound" if src == port else "inbound", size, payload, repeated)


@dataclass
class Snapshot:
    when: float
    utc: str
    wire: Counter
    relay: Counter
    agent: Counter
    streams: dict

    def gap(self, direction):
        return (self.wire[direction + "_tcp"] - self.wire[direction + "_repeated"]
                - self.relay[direction + "_bytes"])

    @property
    def sockets(self):
        return self.relay["connections"] - self.relay["disconnects"]


def difference(after, before):
    delta = after.copy()
    delta.subtract(before)
    assert all(n >= 0 for n in delta.values()), "counter reset"
    return delta


class Capture:
    def __init__(self, port, metrics, leases=None):
        self.port, self.metrics, self.leases = port, metrics, leases
        self.counts = Counter()
        self.lock = threading.Lock()
        self.done = threading.Event()

    def __enter__(self):
        self.sock = socket.socket(socket.AF_PACKET, socket.SOCK_DGRAM, socket.htons(ETH_P_IP))
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8 * 1024 * 1024)
        self.sock.bind(("lo", ETH_P_IP))
        self.sock.settimeout(.1)
        self.pool = ThreadPoolExecutor(max_workers=1)
        self.reader = self.pool.submit(self._count)
        return self

    def __exit__(self, *_):
        self.done.set()
        self.pool.shutdown()
        self.sock.close()
        self.reader.result()

    def _count(self):
        next_seq = {}
        while not self.done.is_set():
            try:
                header, addr = self.sock.recvfrom(40)
            except TimeoutError:
                continue
            result = packet(header, addr[2], self.port, next_seq)
            if result:
                with self.lock:
                    self.record(header, *result)

    def record(self, header, direction, size, payload, repeated):
        self.counts[direction + "_ip"] += size
        self.counts[direction + "_tcp"] += payload
        self.counts[direction + "_repeated"] += repeated
        self.counts[direction + "_packets"] += 1

    def snapshot(self):
        if self.reader.done():
            self.reader.result()
        _, dropped = struct.unpack("II", self.sock.getsockopt(SOL_PACKET, PACKET_STATISTICS, 8))
        assert not dropped, f"packet socket dropped {dropped} packets"
        with self.lock:
            when, wire = time.monotonic(), self.counts.copy()
            utc = datetime.now(timezone.utc).isoformat(timespec="milliseconds")
        relay = json.loads(self.metrics.read_text())
        for stage in ("setup", "idle", "traffic"):
            assert relay[stage + "_bytes"] == relay[stage + "_inbound_bytes"] + relay[stage + "_outbound_bytes"]
        for direction in ("inbound", "outbound"):
            assert relay[direction + "_bytes"] == sum(
                relay[stage + "_" + direction + "_bytes"] for stage in ("setup", "idle", "traffic")
            )
        assert relay["relayed_bytes"] == relay["relayed_outbound_bytes"] <= relay["relayed_inbound_bytes"]
        agent = Counter()
        if self.leases and self.leases.exists():
            for key, value in json.loads(self.leases.read_text()).items():
                if isinstance(value, dict):
                    agent.update({key + "_" + k: v for k, v in value.items()})
                else:
                    agent[key] = value
        streams = relay.pop("streams")
        for counters in streams.values():
            for d in ("inbound", "outbound"):
                assert 0 <= counters[d + "_delta"] <= counters[d + "_bytes"]
            assert counters["outbound_bytes"] <= counters["inbound_bytes"]
        return Snapshot(when, utc, wire, Counter(relay), agent, streams)

    def boundary(self, start=None):
        # The relay atomically publishes once a second. Wait for a fresh
        # snapshot, then compare TCP payload in each direction. A publication
        # can straddle a burst, so try subsequent ticks before failing.
        previous_gap = None
        point = None
        deadline = time.monotonic() + 5
        stamp = self.metrics.stat().st_mtime_ns
        while time.monotonic() < deadline:
            time.sleep(.003)
            changed = self.metrics.stat().st_mtime_ns
            if changed == stamp:
                continue
            stamp = changed
            point = self.snapshot()
            relay = point.relay
            if point.gap("outbound") != 0:
                continue
            gap = point.gap("inbound")
            if start and gap == start.gap("inbound"):
                return point
            # Forwarding stops on the first EOF. Opposite-direction bytes
            # can reach the kernel without being read by the relay. Only
            # accept an increased gap after closure and two stable samples.
            if gap >= 0 and gap == previous_gap and (
                start is None or (relay["disconnects"] > start.relay["disconnects"]
                                  and gap > start.gap("inbound"))
            ):
                return point
            previous_gap = gap
        raise AssertionError(f"could not reconcile relay TCP counters: {point}")


class Baseline(Capture):
    def __init__(self, seconds, port, metrics, leases, presence=DEFAULT_PRESENCE):
        if seconds < 11:
            raise ValueError("Allow at least 11 seconds per idle sample")
        super().__init__(port, metrics, leases)
        self.seconds = seconds
        self.presence = presence

    def begin(self):
        self.start = self.boundary()

    def finish(self, name, sockets, *, hold=0):
        if hold:
            # Leave a fraction of a tick to observe the final publication.
            time.sleep(hold - .25)
        else:
            # Allow the independently published agent counters to catch up.
            time.sleep(1)
        end = self.boundary(self.start)
        elapsed = end.when - self.start.when
        wire = difference(end.wire, self.start.wire)
        relay = difference(end.relay, self.start.relay)
        agent = difference(end.agent, self.start.agent)
        wire["inbound_unread"] = end.gap("inbound") - self.start.gap("inbound")
        wire["combined_ip"] = wire["inbound_ip"] + wire["outbound_ip"]
        sample = dict(window=name, start_utc=self.start.utc, end_utc=end.utc, presence_seconds=self.presence,
                      seconds=round(elapsed, 4), topology="Linux/lo IPv4, one private relay",
                      sockets_start=self.start.sockets, sockets_end=end.sockets, wire=wire, relay=relay, agent=agent)
        if hold:
            assert not relay["connections"] and not relay["disconnects"]
            assert not relay["registrations"] and not relay["circuits"]
            assert len(end.streams) == sockets - 1 and end.streams.keys() == self.start.streams.keys()
            # Each direction includes both legs. No socket or shared control
            # overhead can be attributed to these live streams.
            for d in ("inbound", "outbound"):
                key = d + "_bytes"
                total = sum(c[key] - self.start.streams[k][key] for k, c in end.streams.items())
                assert total == relay["relayed_" + key]
            assert not relay["discovery_queries"] and not relay["setup_bytes"]
            assert not agent["worker_data_frames"] and not agent["provider_data_frames"]
            assert not agent["starts"]
            if name == "active_control":
                # The agent publishes once a second, independently of the relay.
                assert abs(agent["renewals"] - 4 * elapsed) <= 5
                assert not agent["idle_beats"]
            else:
                assert not agent["renewals"]
                # One exchange per quiet interval on each live link. Allow
                # for sampling on either side of the publication boundary.
                lower = max(int((elapsed - 1) / self.presence), int(hold >= self.presence))
                upper = int((elapsed + 1) / self.presence) + 1
                # Any role traffic postpones the agent's own ping.
                assert (lower if sockets == 1 else 0) <= agent["agent_probes"] <= upper
                for role, connected in (("worker", sockets >= 2), ("provider", sockets >= 3)):
                    frames = agent[role + "_control_frames"]
                    assert 2 * lower <= frames <= 2 * upper if connected else frames == 0
                assert lower <= agent["idle_beats"] <= upper if sockets >= 2 else not agent["idle_beats"]
                # A sub-interval window can be completely silent.
                if hold >= self.presence:
                    sample["projected_30d_MB"] = {
                        d: round(wire[d + "_ip"] * 30 * 86400 / elapsed / 1e6, 3)
                        for d in ("inbound", "outbound", "combined")
                    }
        assert end.sockets == sockets, sample
        print("TRAFFIC", json.dumps(sample, sort_keys=True), flush=True)
        self.start = end
        return sample
