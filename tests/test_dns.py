"""Unit checks for the wildcard DNS forwarder. No live DNS or route changes."""
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
from pathlib import Path
import socket
import struct
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
_loader = SourceFileLoader("vpn_split_dns", str(ROOT / "vpn-split-dns"))
dns = module_from_spec(spec_from_loader(_loader.name, _loader))
_loader.exec_module(dns)


def encode(name):
    return b"".join(bytes([len(p)]) + p.encode() for p in name.split(".")) + b"\0"


def query(name, qid=0x1234):
    return struct.pack(">HHHHHH", qid, 0x0100, 1, 0, 0, 0) + encode(name) + struct.pack(">HH", 1, 1)


def answer(name, ips, rcode=0, cname="edge.cdn.example"):
    """Reply with a CNAME to `cname` (compressed owner) followed by A records on the CNAME target."""
    q = query(name)
    head = struct.pack(">HHHHHH", 0x1234, 0x8180 | rcode, 1, 1 + len(ips), 0, 0)
    body = q[12:]
    target = encode(cname)
    records = b"\xc0\x0c" + struct.pack(">HHIH", 5, 1, 60, len(target)) + target
    target_ptr = 12 + len(body) + 12
    for ip in ips:
        records += struct.pack(">HHHIH", 0xC000 | target_ptr, 1, 1, 60, 4) + socket.inet_aton(ip)
    return head + body + records


class ForwarderTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.run_dir = self.temp.name
        Path(self.run_dir, "wildcards").write_text("stg.example\n")
        dns._learned.clear()

    def patch(self, name, value):
        patcher = mock.patch.object(dns, name, value)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_parses_question_and_compressed_answers(self):
        reply = answer("Admin.SWS.stg.example", ["198.51.100.1", "198.51.100.2"])
        self.assertEqual(dns.question(reply)[0], "admin.sws.stg.example")
        self.assertEqual(dns.a_records(reply), ["198.51.100.1", "198.51.100.2"])
        self.assertEqual(dns.a_records(answer("x.stg.example", ["198.51.100.1"], rcode=3)), [])

    def test_matches_subdomains_only(self):
        self.assertTrue(dns.matches("a.b.stg.example", ["stg.example"]))
        self.assertFalse(dns.matches("a\nhost.stg.example 6.6.6.6\nb.stg.example", ["stg.example"]))
        self.assertFalse(dns.matches("a b.stg.example", ["stg.example"]))
        self.assertFalse(dns.matches("a\n.stg.example", ["stg.example"]))
        self.assertFalse(dns.matches("stg.example", ["stg.example"]))
        self.assertFalse(dns.matches("evilstg.example", ["stg.example"]))

    def test_servfail_keeps_id_and_question(self):
        q = query("a.stg.example")
        reply = dns.servfail(q)
        self.assertEqual(reply[:2], q[:2])
        self.assertEqual(reply[3] & 0x0F, 2)
        self.assertEqual(dns.question(reply)[0], "a.stg.example")

    def test_upstream_prefers_matching_split_dns_resolver(self):
        text = ("DNS configuration\n\nresolver #1\n  nameserver[0] : 10.1.0.2\n  nameserver[1] : 8.8.8.8\n\n"
                "resolver #2\n  domain   : stg.example\n  nameserver[0] : 127.0.0.1\n  port     : 53535\n\n"
                "resolver #3\n  domain   : example\n  nameserver[0] : 10.9.0.1\n\n"
                "resolver #4\n  domain   : internal.stg.example\n  nameserver[0] : 10.9.0.2\n\n"
                "DNS configuration (for scoped queries)\n\nresolver #1\n  nameserver[0] : 9.9.9.9\n")
        self.assertEqual(dns.parse_upstreams(text, "a.internal.stg.example", 53535), ["10.9.0.2"])
        self.assertEqual(dns.parse_upstreams(text, "a.stg.example", 53535), ["10.9.0.1"])
        self.assertEqual(dns.parse_upstreams(text, "a.other.test", 53535), ["10.1.0.2", "8.8.8.8"])

    def test_upstreams_loads_on_first_query_even_at_low_monotonic_clock(self):
        text = "DNS configuration\n\nresolver #1\n  nameserver[0] : 10.1.0.2\n"
        self.patch("_scutil_cache", (0.0, ""))
        self.patch("time", mock.Mock(monotonic=lambda: 0.05))
        self.patch("subprocess", mock.Mock(run=lambda *a, **k: mock.Mock(stdout=text)))
        self.assertEqual(dns.upstreams("a.stg.example", 53535), ["10.1.0.2"])

    def test_upstreams_keep_last_config_when_refresh_times_out(self):
        text = "DNS configuration\n\nresolver #1\n  nameserver[0] : 10.1.0.2\n"
        self.patch("_scutil_cache", (0.0, text))
        self.patch("time", mock.Mock(monotonic=lambda: 100.0))

        def slow(*args, **kwargs):
            raise dns.subprocess.TimeoutExpired("scutil", 5)
        self.patch("subprocess", mock.Mock(run=slow, TimeoutExpired=dns.subprocess.TimeoutExpired))
        self.assertEqual(dns.upstreams("a.stg.example", 53535), ["10.1.0.2"])

    def test_unreachable_upstream_is_tried_last_after_a_failure(self):
        reply = answer("a.stg.example", ["198.51.100.1"])
        calls = []

        def exchange(server, q):
            calls.append(server)
            if server == "10.1.0.2":
                raise OSError("timeout")
            return reply
        self.patch("upstreams", lambda name, port: ["10.1.0.2", "8.8.8.8"])
        self.patch("exchange", exchange)
        self.patch("wait_for_routes", lambda run_dir, ips: None)
        self.patch("_failed", {})
        dns.resolve(self.run_dir, 53535, query("a.stg.example"))
        dns.resolve(self.run_dir, 53535, query("b.stg.example"))
        self.assertEqual(calls, ["10.1.0.2", "8.8.8.8", "8.8.8.8"])

    def test_route_lookup_failure_still_returns_answer(self):
        reply = answer("a.stg.example", ["198.51.100.1"])
        self.patch("upstreams", lambda name, port: ["192.0.2.53"])
        self.patch("exchange", lambda server, q: reply)

        def slow(run_dir, ips):
            raise dns.subprocess.TimeoutExpired("route", 2)
        self.patch("wait_for_routes", slow)
        self.assertEqual(dns.resolve(self.run_dir, 53535, query("a.stg.example")), reply)

    def test_resolve_learns_matching_routable_ips_once(self):
        reply = answer("a.stg.example", ["198.51.100.1", "127.0.0.1"])
        waited = []
        self.patch("upstreams", lambda name, port: ["192.0.2.53"])
        self.patch("exchange", lambda server, q: reply)
        self.patch("wait_for_routes", lambda run_dir, ips: waited.append(ips))
        self.assertEqual(dns.resolve(self.run_dir, 53535, query("a.stg.example")), reply)
        dns.resolve(self.run_dir, 53535, query("a.stg.example"))
        self.assertEqual(Path(self.run_dir, "learned").read_text(), "a.stg.example 198.51.100.1\n")
        self.assertEqual(waited, [["198.51.100.1"]], "known IPs must not wait again")

    def test_resolve_ignores_unlisted_names_and_reports_upstream_failure(self):
        self.patch("upstreams", lambda name, port: ["192.0.2.53"])
        self.patch("exchange", lambda server, q: answer("stg.example", ["198.51.100.1"]))
        dns.resolve(self.run_dir, 53535, query("stg.example"))
        self.assertFalse(Path(self.run_dir, "learned").exists())

        def down(server, q):
            raise OSError("timeout")
        self.patch("exchange", down)
        self.assertEqual(dns.resolve(self.run_dir, 53535, query("a.stg.example"))[3] & 0x0F, 2)

    def test_wait_skips_when_split_not_applied(self):
        Path(self.run_dir, "state").write_text("applied=full\n")
        self.patch("route_iface", lambda ip: self.fail("route lookup without split"))
        dns.wait_for_routes(self.run_dir, ["198.51.100.1"])


if __name__ == "__main__":
    unittest.main()
