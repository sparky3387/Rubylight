"""Tests for loopback HTTP/HTTPS host probing, XML parsing, and cert pinning."""

from __future__ import annotations

import base64
import hashlib
import http.server
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "py_modules"))

from nightjar_decky.config import CachedApp, ClientIdentity, PairedHost
from nightjar_decky.host_probe import (
    parse_applist_xml,
    parse_serverinfo_xml,
    pem_cert_sha256,
    probe_host,
    probe_hosts,
)


SERVERINFO_BUSY_XML = b"""<?xml version="1.0" encoding="utf-8"?>
<root status_code="200">
  <hostname>LIVING-ROOM-PC</hostname>
  <appversion>7.1.431.-1</appversion>
  <state>SUNSHINE_SERVER_BUSY</state>
  <currentgame>42</currentgame>
  <PairStatus>1</PairStatus>
  <HttpsPort>47984</HttpsPort>
</root>
"""

APPLIST_XML = """<?xml version="1.0" encoding="utf-8"?>
<root status_code="200">
  <App>
    <ID>42</ID>
    <AppTitle>\u200bHollow Knight</AppTitle>
    <UUID>hk-uuid-42</UUID>
  </App>
  <App>
    <ID>7</ID>
    <AppTitle>Desktop</AppTitle>
    <UUID>desktop-uuid</UUID>
  </App>
</root>
""".encode("utf-8")


class _MockHostHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        if self.path.startswith("/serverinfo"):
            body = SERVERINFO_BUSY_XML
        elif self.path.startswith("/applist"):
            body = APPLIST_XML
        else:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/xml")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        return


def _unused_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


class HostProbeTests(unittest.TestCase):
    def test_pem_cert_sha256(self) -> None:
        der = b"\x30\x82\x01\x0a"
        pem = (
            "-----BEGIN CERTIFICATE-----\n"
            + base64.b64encode(der).decode("ascii")
            + "\n-----END CERTIFICATE-----\n"
        )
        self.assertEqual(pem_cert_sha256(pem), hashlib.sha256(der).digest())
        self.assertIsNone(pem_cert_sha256("not a certificate"))

    def test_xml_parsers(self) -> None:
        info = parse_serverinfo_xml(SERVERINFO_BUSY_XML)
        self.assertIsNotNone(info)
        assert info is not None
        self.assertEqual(info["hostname"], "LIVING-ROOM-PC")
        self.assertEqual(info["current_game"], 42)
        self.assertTrue(info["paired_live"])

        apps = parse_applist_xml(APPLIST_XML, running_app_id=42)
        self.assertEqual(len(apps), 2)
        self.assertEqual(apps[0].name, "Hollow Knight")
        self.assertEqual(apps[0].uuid, "hk-uuid-42")
        self.assertTrue(apps[0].running)
        self.assertFalse(apps[1].running)

        self.assertIsNone(parse_serverinfo_xml(b"<broken"))
        self.assertEqual(parse_applist_xml(b"<broken"), ())

    def test_free_host_clears_stale_currentgame_and_busy_parses_currentgameuuid(self) -> None:
        stale_free_xml = b"""<?xml version="1.0" encoding="utf-8"?>
<root status_code="200">
  <hostname>IDLE-PC</hostname>
  <state>SUNSHINE_SERVER_FREE</state>
  <currentgame>42</currentgame>
  <currentgameuuid>stale-uuid-42</currentgameuuid>
  <PairStatus>1</PairStatus>
</root>
"""
        free_info = parse_serverinfo_xml(stale_free_xml)
        self.assertIsNotNone(free_info)
        assert free_info is not None
        self.assertEqual(free_info["current_game"], 0)
        self.assertIsNone(free_info["current_game_uuid"])

        busy_uuid_xml = b"""<?xml version="1.0" encoding="utf-8"?>
<root status_code="200">
  <hostname>BUSY-PC</hostname>
  <state>SUNSHINE_SERVER_BUSY</state>
  <currentgame>99</currentgame>
  <currentgameuuid>live-uuid-99</currentgameuuid>
  <PairStatus>1</PairStatus>
</root>
"""
        busy_info = parse_serverinfo_xml(busy_uuid_xml)
        self.assertIsNotNone(busy_info)
        assert busy_info is not None
        self.assertEqual(busy_info["current_game"], 99)
        self.assertEqual(busy_info["current_game_uuid"], "live-uuid-99")

        # When /applist is unavailable and cache is empty, HTTP fallback still resolves
        # running_app_ref from <currentgameuuid> so Resume works.
        host = PairedHost(
            unique_id="host-uuid-fallback",
            name="Busy PC",
            alias=None,
            address="127.0.0.1",
            http_port=47989,
            https_port=47984,
            candidate_addresses=("127.0.0.1",),
            paired=True,
        )
        with mock.patch("nightjar_decky.host_probe._fetch_http", return_value=busy_uuid_xml):
            res = probe_host(host, identity=None)
        self.assertTrue(res.online)
        self.assertEqual(res.running_app_id, 99)
        self.assertEqual(res.running_app_uuid, "live-uuid-99")
        self.assertEqual(res.running_app_ref, "live-uuid-99")

    def test_loopback_http_probe_and_offline_host(self) -> None:
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _MockHostHandler)
        port = int(server.server_address[1])
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            closed_port = _unused_loopback_port()
            online_host = PairedHost(
                unique_id="host-online",
                name="Online PC",
                alias=None,
                address="127.0.0.1",
                http_port=port,
                https_port=closed_port,
                candidate_addresses=("127.0.0.1",),
                cached_apps=(CachedApp(id=42, name="Hollow Knight", uuid="hk-uuid-42"),),
                paired=True,
            )
            offline_host = PairedHost(
                unique_id="host-offline",
                name="Offline PC",
                alias=None,
                address="127.0.0.1",
                http_port=closed_port,
                https_port=closed_port,
                candidate_addresses=("127.0.0.1",),
                paired=True,
            )

            results = probe_hosts([online_host, offline_host], identity=None, timeout=1.0)
            self.assertEqual(len(results), 2)
            self.assertTrue(results[0].online)
            self.assertEqual(results[0].transport, "http")
            self.assertEqual(results[0].running_app_id, 42)
            self.assertEqual(results[0].running_app_name, "Hollow Knight")
            self.assertEqual(results[0].running_app_ref, "hk-uuid-42")
            self.assertEqual(results[0].hostname_live, "LIVING-ROOM-PC")

            self.assertFalse(results[1].online)
            self.assertEqual(results[1].transport, "offline")
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2.0)

    def test_certificate_mismatch_does_not_fall_back_to_http(self) -> None:
        der = b"\x30\x82\x01\x0a"
        pem = (
            "-----BEGIN CERTIFICATE-----\n"
            + base64.b64encode(der).decode("ascii")
            + "\n-----END CERTIFICATE-----\n"
        )
        host = PairedHost(
            unique_id="host-pin",
            name="Pinned PC",
            alias=None,
            address="127.0.0.1",
            http_port=47989,
            https_port=47984,
            candidate_addresses=("127.0.0.1",),
            server_certificate=pem,
            paired=True,
        )
        dummy_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        with (
            mock.patch(
                "nightjar_decky.host_probe._fetch_https",
                side_effect=ssl.SSLError("Pinned host certificate mismatch"),
            ),
            mock.patch("nightjar_decky.host_probe._fetch_http") as mock_http,
        ):
            res = probe_host(host, identity=None, ssl_ctx=dummy_ctx)
        self.assertFalse(res.online)
        self.assertEqual(res.paired_live, False)
        self.assertIn("mismatch", (res.error or "").lower())
        mock_http.assert_not_called()

    def test_pin_mismatch_probes_remaining_candidates_and_blocks_all_pin_errors_from_http(
        self,
    ) -> None:
        from nightjar_decky.host_probe import _CertificatePinError

        der = b"\x30\x82\x01\x0a"
        pem = (
            "-----BEGIN CERTIFICATE-----\n"
            + base64.b64encode(der).decode("ascii")
            + "\n-----END CERTIFICATE-----\n"
        )
        host = PairedHost(
            unique_id="host-multi",
            name="Multi-Addr PC",
            alias=None,
            address="192.168.1.50",
            http_port=47989,
            https_port=47984,
            candidate_addresses=("192.168.1.50", "100.64.0.10"),
            server_certificate=pem,
            paired=True,
        )
        dummy_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)

        # First candidate has a reassigned IP (pin mismatch), second succeeds over pinned HTTPS.
        def fake_https(address: str, _port: int, path: str, **_kwargs: object) -> bytes:
            if address == "192.168.1.50":
                raise _CertificatePinError("Pinned host certificate mismatch")
            if path.startswith("/serverinfo"):
                return SERVERINFO_BUSY_XML
            return APPLIST_XML

        with (
            mock.patch("nightjar_decky.host_probe._fetch_https", side_effect=fake_https),
            mock.patch("nightjar_decky.host_probe._fetch_http") as mock_http,
        ):
            res = probe_host(host, identity=None, ssl_ctx=dummy_ctx)
        self.assertTrue(res.online)
        self.assertEqual(res.transport, "https")
        self.assertEqual(res.active_address, "100.64.0.10")
        mock_http.assert_not_called()

        # Non-"mismatch" pin errors (missing peer cert / missing TLS socket) also block HTTP fallback.
        for err in (
            _CertificatePinError("Peer presented no TLS certificate"),
            _CertificatePinError("TLS socket unavailable for certificate verification"),
        ):
            with (
                mock.patch("nightjar_decky.host_probe._fetch_https", side_effect=err),
                mock.patch("nightjar_decky.host_probe._fetch_http") as mock_http,
            ):
                blocked = probe_host(host, identity=None, ssl_ctx=dummy_ctx)
            self.assertFalse(blocked.online)
            self.assertEqual(blocked.paired_live, False)
            self.assertEqual(blocked.transport, "https")
            mock_http.assert_not_called()

    def test_loopback_pinned_https_probe_when_openssl_available(self) -> None:
        openssl = shutil.which("openssl")
        if not openssl:
            self.skipTest("openssl not available on PATH")

        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            srv_cert = tmp_dir / "server.crt"
            srv_key = tmp_dir / "server.key"
            cli_cert = tmp_dir / "client.crt"
            cli_key = tmp_dir / "client.key"

            for cert_path, key_path, cn in (
                (srv_cert, srv_key, "nightjar-test-host"),
                (cli_cert, cli_key, "nightjar-test-client"),
            ):
                proc = subprocess.run(
                    [
                        openssl,
                        "req",
                        "-x509",
                        "-newkey",
                        "rsa:2048",
                        "-keyout",
                        str(key_path),
                        "-out",
                        str(cert_path),
                        "-days",
                        "1",
                        "-nodes",
                        "-subj",
                        f"/CN={cn}",
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if proc.returncode != 0:
                    self.skipTest(f"openssl cert generation failed: {proc.stderr.strip()}")

            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _MockHostHandler)
            srv_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            srv_ctx.load_cert_chain(certfile=str(srv_cert), keyfile=str(srv_key))
            server.socket = srv_ctx.wrap_socket(server.socket, server_side=True)
            port = int(server.server_address[1])
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                identity = ClientIdentity(
                    unique_id="0123456789ABCDEF",
                    certificate_pem=cli_cert.read_text(encoding="utf-8"),
                    private_key_pem=cli_key.read_text(encoding="utf-8"),
                )
                host = PairedHost(
                    unique_id="host-https",
                    name="HTTPS PC",
                    alias=None,
                    address="127.0.0.1",
                    http_port=_unused_loopback_port(),
                    https_port=port,
                    candidate_addresses=("127.0.0.1",),
                    server_certificate=srv_cert.read_text(encoding="utf-8"),
                    paired=True,
                )
                res = probe_host(host, identity=identity, timeout=2.0)
                self.assertTrue(res.online)
                self.assertEqual(res.transport, "https")
                self.assertEqual(res.running_app_id, 42)
                self.assertEqual(res.running_app_name, "Hollow Knight")
                self.assertEqual(res.running_app_ref, "hk-uuid-42")
                self.assertEqual(len(res.apps), 2)

                # Wrong pinned cert must be rejected cleanly.
                bad_host = PairedHost(
                    unique_id="host-bad-pin",
                    name="Bad Pin PC",
                    alias=None,
                    address="127.0.0.1",
                    http_port=_unused_loopback_port(),
                    https_port=port,
                    candidate_addresses=("127.0.0.1",),
                    server_certificate=cli_cert.read_text(encoding="utf-8"),
                    paired=True,
                )
                bad_res = probe_host(bad_host, identity=identity, timeout=2.0)
                self.assertFalse(bad_res.online)
                self.assertIn("mismatch", (bad_res.error or "").lower())
            finally:
                server.shutdown()
                server.server_close()
                thread.join(timeout=2.0)

    def test_concurrent_candidates_return_early_on_fast_ip_and_skip_timed_out_http(self) -> None:
        pem = (
            "-----BEGIN CERTIFICATE-----\n"
            + base64.b64encode(b"\x30\x82\x01\x0a").decode("ascii")
            + "\n-----END CERTIFICATE-----\n"
        )
        host = PairedHost(
            unique_id="host-multi",
            name="Multi IP PC",
            alias=None,
            address="192.168.1.50",
            http_port=47989,
            https_port=47984,
            candidate_addresses=("192.168.1.50", "100.64.0.10", "192.168.1.50"),
            server_certificate=pem,
            paired=True,
        )
        dummy_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)

        def fake_https_fast_win(address: str, _port: int, path: str, **_kwargs: object) -> bytes:
            if address == "192.168.1.50":
                time.sleep(0.35)
                raise TimeoutError("timed out")
            if path.startswith("/serverinfo"):
                return SERVERINFO_BUSY_XML
            return APPLIST_XML

        start = time.monotonic()
        with (
            mock.patch("nightjar_decky.host_probe._fetch_https", side_effect=fake_https_fast_win),
            mock.patch("nightjar_decky.host_probe._fetch_http") as mock_http,
        ):
            res = probe_host(host, identity=None, timeout=0.5, ssl_ctx=dummy_ctx)
        elapsed = time.monotonic() - start
        self.assertTrue(res.online)
        self.assertEqual(res.active_address, "100.64.0.10")
        self.assertEqual(res.transport, "https")
        self.assertLess(elapsed, 0.25, f"should return without waiting on slow candidate ({elapsed:.3f}s)")
        mock_http.assert_not_called()

        # Timed-out HTTPS candidates are not re-probed over HTTP; connection-refused candidate still tries HTTP.
        http_calls: list[str] = []

        def fake_https_mixed(address: str, _port: int, _path: str, **_kwargs: object) -> bytes:
            if address == "192.168.1.50":
                raise TimeoutError("connect timed out")
            raise ConnectionRefusedError("https disabled")

        def fake_http_ok(address: str, _port: int, _path: str, **_kwargs: object) -> bytes:
            http_calls.append(address)
            return SERVERINFO_BUSY_XML

        with (
            mock.patch("nightjar_decky.host_probe._fetch_https", side_effect=fake_https_mixed),
            mock.patch("nightjar_decky.host_probe._fetch_http", side_effect=fake_http_ok),
        ):
            res2 = probe_host(host, identity=None, timeout=0.5, ssl_ctx=dummy_ctx)
        self.assertTrue(res2.online)
        self.assertEqual(res2.transport, "http")
        self.assertEqual(res2.active_address, "100.64.0.10")
        self.assertEqual(http_calls, ["100.64.0.10"])


if __name__ == "__main__":
    unittest.main()
