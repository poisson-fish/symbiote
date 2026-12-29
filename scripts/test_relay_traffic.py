"""Synthetic Linux headers only. Exercise the meter without raw socket access."""
import socket
import struct
import unittest

from check_phase954 import DAY, LIMIT, FleetCapture, budget, distribution
from relay_traffic import DEFAULT_PRESENCE, packet


def header(src=7443, dst=40000, seq=0, payload=0, syn=False):
    data = bytearray(40)
    struct.pack_into("!BBH", data, 0, 0x45, 0, 52 + payload)
    data[9] = socket.IPPROTO_TCP
    struct.pack_into("!HHI", data, 20, src, dst, seq)
    data[32] = 8 << 4  # 32-byte TCP header including timestamp options
    data[33] = 2 if syn else 16
    return data


class Accounting(unittest.TestCase):
    def setUp(self):
        self.seq = {}

    def observe(self, data, kind=socket.PACKET_HOST):
        return packet(data, kind, 7443, self.seq)

    def test_loopback_and_headers(self):
        ack = header()
        self.assertIsNone(self.observe(ack, socket.PACKET_OUTGOING))
        self.assertEqual(self.observe(ack), ("outbound", 52, 0, 0))
        self.assertEqual(self.observe(header(40000, 7443)), ("inbound", 52, 0, 0))
        self.assertIsNone(self.observe(header(src=8443)))

    def test_retransmission_and_wraparound(self):
        self.observe(header(seq=2**32 - 3, syn=True))
        first = header(seq=2**32 - 2, payload=5)
        self.assertEqual(self.observe(first), ("outbound", 57, 5, 0))
        self.assertEqual(self.observe(first), ("outbound", 57, 5, 5))
        self.assertEqual(self.observe(header(seq=1, payload=6)), ("outbound", 58, 6, 2))
        self.assertEqual(self.observe(header(seq=7, payload=1)), ("outbound", 53, 1, 0))

    def test_same_ports_different_devices_and_redial(self):
        first, second = bytes([127, 80, 1, 2]), bytes([127, 80, 2, 2])
        worker, sibling = (1, "worker"), (2, "worker")
        meter = FleetCapture(None, {first: worker, second: sibling})

        def record(peer, data):
            start = 16 if struct.unpack_from("!H", data, 20)[0] == 7443 else 12
            data[start:start + 4] = peer
            result = self.observe(data)
            self.assertEqual(result[-1], 0)
            meter.record(bytes(data), *result)

        record(first, header(seq=10, syn=True))
        record(second, header(seq=1000, syn=True))
        record(first, header(seq=11, payload=100))
        record(second, header(seq=1001, payload=200))
        record(first, header(40001, 7443, syn=True))
        record(first, header(dst=40001, syn=True))
        self.assertEqual(meter.counts[worker, "outbound"], 3 * 52 + 100)
        self.assertEqual(meter.counts[sibling, "outbound"], 2 * 52 + 200)
        self.assertEqual(meter.counts[worker, "syn"], 1)
        self.assertEqual(meter.counts[worker, "inbound"], 52)
        self.assertEqual(meter.counts["outbound_ip"], 5 * 52 + 300)

    def test_gap_or_fragment_invalidates_sample(self):
        self.observe(header(syn=True))
        with self.assertRaises(AssertionError):
            self.observe(header(seq=2, payload=5))
        fragmented = header()
        fragmented[6] = 0x20
        with self.assertRaises(AssertionError):
            self.observe(fragmented)


class FleetBudget(unittest.TestCase):
    def test_percentiles_and_strict_per_deployment_limit(self):
        sample = distribution([LIMIT - 1] * 99 + [LIMIT])
        self.assertEqual(sample, dict(median=LIMIT - 1, p95=LIMIT - 1, maximum=LIMIT))
        self.assertEqual(distribution(range(1, 101))["p95"], 95)
        self.assertTrue(budget(100, DAY, DAY, DEFAULT_PRESENCE, LIMIT - 1, set()))
        self.assertIs(budget(100, DAY, DAY, DEFAULT_PRESENCE, sample["maximum"], set()), False)
        self.assertIs(budget(100, DAY, DAY, DEFAULT_PRESENCE, 0, {"missing connection"}), False)

    def test_smoke_runs_never_qualify(self):
        for count, requested, elapsed, presence in [(99, DAY, DAY, 240), (100, DAY - 1, DAY, 240),
                                                     (100, DAY, DAY - 1, 240), (100, DAY, DAY, 5)]:
            self.assertIsNone(budget(count, requested, elapsed, presence, 1, set()))


if __name__ == "__main__":
    unittest.main()
