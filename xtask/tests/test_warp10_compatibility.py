"""Offline contracts for the Warp 10 lane's public API."""

from __future__ import annotations

import contextlib
import errno
import hashlib
import http.client
import io
import json
import os
import socket

# Exercise owned children using fixed argv without a shell.
import subprocess  # ruff: ignore[suspicious-subprocess-import]
import sys
import tempfile
import threading
import time
import unittest
from collections.abc import Generator
from dataclasses import FrozenInstanceError, fields
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from typing import override
from unittest import mock

from xtask.warp10_compatibility import (
    CASES,
    MAX_RESPONSE,
    MAX_SCRIPT,
    TOKEN_ENV,
    EvalClient,
    Kind,
    OracleClient,
    Outcome,
    Problem,
    ValidationError,
    arguments,
    compare,
    decode_stack,
    main,
    normalize,
    redact,
    validate_origin,
    validate_timeout,
)


class ThreadJoinError(RuntimeError):
    """An owned offline server thread failed to stop."""


@contextlib.contextmanager
def executable(source: str) -> Generator[Path, None, None]:
    """Create a stand-in below the public process API."""
    with tempfile.TemporaryDirectory(prefix="warp10-lane-test-") as directory:
        binary = Path(directory) / "eval-child"
        binary.write_text(f"#!{sys.executable}\n{source}\n", encoding="utf-8")
        binary.chmod(0o700)
        yield binary


@contextlib.contextmanager
def oracle_server(
    body: bytes = b"[1]",
    status: int = 200,
    error_header: str | None = None,
) -> Generator[tuple[str, list[tuple[str, bytes, str | None]]], None, None]:
    """Serve offline replies and always join the server."""
    requests: list[tuple[str, bytes, str | None]] = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            count = int(self.headers.get("Content-Length", "0"))
            received = self.rfile.read(count)
            requests.append(
                (self.path, received, self.headers.get("Authorization"))
            )
            reply = b'["3.5.0"]' if received == b"REV" else body
            self.send_response(status)
            self.send_header("Content-Length", str(len(reply)))
            if error_header is not None:
                self.send_header("X-Warp10-Error-Message", error_header)
            self.end_headers()
            self.wfile.write(reply)

        @override
        def log_message(self, _format: str, *args: object) -> None:
            # Fixture logs must not expose source or headers.
            return

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.01}
        )
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", requests
        finally:
            server.shutdown()
            worker.join(timeout=2)
            if worker.is_alive():
                raise ThreadJoinError


def drip_response(connection: socket.socket, stop: threading.Event) -> None:
    """Send slow fixture headers until the driver closes."""
    connection.settimeout(1)
    connection.recv(MAX_SCRIPT)
    reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]"
    for byte in reply:
        if stop.wait(0.01):
            break
        try:
            connection.sendall(bytes([byte]))
        except (BrokenPipeError, ConnectionResetError):
            # Deadline cancellation intentionally closes the socket.
            break


class OfflineTestCase(unittest.TestCase):
    """Keep the operator's bearer out of all offline fixtures."""

    @override
    def setUp(self) -> None:
        """Exclude the operator's bearer from offline tests."""
        environment = mock.patch.dict(os.environ, {TOKEN_ENV: ""})
        environment.start()
        self.addCleanup(environment.stop)


class Warp10CompatibilityTests(OfflineTestCase):
    """Check guards, records and JSON comparison semantics."""

    def test_catalog_is_deterministic_and_has_no_answers(self) -> None:
        """Require unique, bounded cases without stored goldens."""
        names = [case.name for case in CASES]
        self.assertEqual(
            len(names), len(set(names)), "case names must be unique"
        )
        for case in CASES:
            with self.subTest(case=case.name):
                self.assertLessEqual(len(case.script.encode()), MAX_SCRIPT)
                self.assertNotIn("UPDATE", case.script, "no oracle writes")
                self.assertNotIn("DELETE", case.script, "no oracle deletions")
                self.assertNotIn(
                    "expected",
                    {item.name for item in fields(case)},
                    "oracle supplies answers",
                )
                self.assertNotIn(case.script, repr(case), "repr hides source")

    def test_numeric_loopback_origins(self) -> None:
        """Accept IPv4/IPv6 loopback, never credentials or hosts."""
        for url in ("http://127.0.0.1:18080", "https://[::1]:443/"):
            with self.subTest(url=url):
                self.assertIsNotNone(validate_origin(url).hostname)
        for url in (
            "http://example.com",
            "http://localhost",
            "http://10.0.0.1",
            "file:///tmp/oracle",
            "http://credential@127.0.0.1",
            "http://user:credential@127.0.0.1",
            "http://127.0.0.1/x",
            "http://127.0.0.1?token=sentinel",
            "http://127.0.0.1/#fragment",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://[::1",
            "\nhttp://127.0.0.1",
            "http://127.0.0.1?",
            "http://127.0.0.1#",
            "http://127.0.0.1\t",
        ):
            with self.subTest(url=url), self.assertRaises(ValueError):
                validate_origin(url)

    def test_records_are_frozen_and_slotted(self) -> None:
        """Require immutable, fixed-layout execution records."""
        for record in (CASES[0], Outcome(Kind.OK)):
            with self.subTest(record=type(record).__name__):
                self.assertFalse(
                    hasattr(record, "__dict__"), "records must use slots"
                )
                with self.assertRaises(FrozenInstanceError):
                    setattr(record, fields(record)[0].name, None)

    def test_origin_preserves_parse_exception_cause(self) -> None:
        """Chain original URL/IP/port errors behind safe text."""
        for url in (
            "http://localhost",
            "http://127.0.0.1:99999",
            "http://[::1",
        ):
            with (
                self.subTest(url=url),
                self.assertRaises(ValidationError) as raised,
            ):
                validate_origin(url)
            self.assertIs(raised.exception.problem, Problem.ORIGIN)
            self.assertIsInstance(raised.exception.__cause__, ValueError)
        with self.assertRaises(ValidationError) as rejected:
            validate_origin("http://127.0.0.1/disallowed")
        self.assertIsNone(
            rejected.exception.__cause__, "policy rejection has no parse error"
        )

    def test_timeout_guards_survive_optimization(self) -> None:
        """All entry points reject disabled or unbounded deadlines."""
        for timeout in (0, -1, float("nan"), float("inf"), 30.01):
            with self.subTest(timeout=timeout):
                with self.assertRaises(ValueError):
                    validate_timeout(timeout)
                with self.assertRaises(ValueError):
                    OracleClient("http://127.0.0.1", timeout)
                with self.assertRaises(ValueError):
                    EvalClient(Path("unused"), timeout)
        validate_timeout(0.01)
        validate_timeout(30)

    def test_cli_requires_explicit_live_origin(self) -> None:
        """Require an explicit live origin; listing stays offline."""
        for argv in (
            [],
            ["--oracle-url", "http://localhost"],
            ["--timeout", "nan"],
        ):
            with self.subTest(argv=argv), mock.patch("sys.stderr"):
                with self.assertRaises(SystemExit) as raised:
                    arguments(argv)
                self.assertEqual(raised.exception.code, 2)
        self.assertTrue(arguments(["--list-cases"]).list_cases)
        with mock.patch("sys.stdout", new_callable=io.StringIO) as listing:
            self.assertEqual(
                main(["--list-cases", "--case", "stack.order"]), 0
            )
        self.assertEqual(listing.getvalue(), "stack.order\n")

    def test_bearer_header_injection_is_rejected(self) -> None:
        """Reject bearer whitespace, controls and Unicode."""
        for token in ("sentinel\r\nx: y", "sentinel value", "é", "\x7f"):
            with self.subTest(token=token), self.assertRaises(ValueError):
                OracleClient("http://127.0.0.1", 1, token)

    def test_json_normalizes_only_semantic_spelling(self) -> None:
        """Ignore object order, numeric spelling and escapes."""
        first = decode_stack(b'[{"z":1.0,"a":"\\u00e9"},1e3]')
        second = decode_stack('[{"a":"é","z":1},1000.00]'.encode())
        self.assertEqual(compare(first, second), "match")

    def test_json_does_not_round_large_numbers(self) -> None:
        """Retain differences beyond binary64 precision."""
        for first, second in (
            (b"[9007199254740993]", b"[9007199254740992]"),
            (b"[1.0000000000000001]", b"[1.0000000000000002]"),
        ):
            with self.subTest(first=first):
                self.assertEqual(
                    compare(decode_stack(first), decode_stack(second)),
                    "mismatch",
                    "comparison must not use lossy floats",
                )

    def test_json_preserves_types_order_and_signed_zero(self) -> None:
        """Retain types, array order, null and negative zero."""
        for first, second in (
            (b"[true]", b"[1]"),
            (b"[false]", b"[0]"),
            (b"[1,2]", b"[2,1]"),
            (b'["1"]', b"[1]"),
            (b"[null]", b"[]"),
            (b"[-0.0]", b"[0]"),
            (b'["NaN"]', b"[null]"),
            (b"[{}]", b"[[]]"),
        ):
            with self.subTest(first=first):
                self.assertEqual(
                    compare(decode_stack(first), decode_stack(second)),
                    "mismatch",
                )

    def test_invalid_json_never_becomes_a_success(self) -> None:
        """Reject malformed, ambiguous and nonfinite JSON."""
        for raw in (
            b"not json",
            b"{}",
            b"null",
            b"[NaN]",
            b"[Infinity]",
            b"[-Infinity]",
            b'[{"x":1,"x":2}]',
            b'["\xff"]',
            b"[] trailing",
            b"[" * 2000,
            b"[" * 600 + b"0" + b"]" * 600,
            b"[1e1000000000000000000000000000000000000000]",
        ):
            with self.subTest(raw=raw[:30]):
                result = decode_stack(raw)
                self.assertEqual(result.kind, Kind.INVALID_JSON)
                self.assertIsNone(
                    result.stack_json, "invalid bodies stay hidden"
                )
                self.assertIsNotNone(result.error_type)
                self.assertEqual(
                    result.body_sha256, hashlib.sha256(raw).hexdigest()
                )

    def test_json_response_bound(self) -> None:
        """Reject an oversized otherwise valid JSON response."""
        result = decode_stack(b'["' + b"x" * MAX_RESPONSE + b'"]')
        self.assertEqual(result.kind, Kind.OUTPUT_LIMIT)
        self.assertIsNone(result.stack_json)

    def test_normalization_rejects_non_json_inputs(self) -> None:
        """Reject normalization of non-JSON Python values."""
        with self.assertRaises(TypeError):
            normalize(object())

    def test_equal_failures_are_never_matches(self) -> None:
        """Never treat equal errors as a matching result."""
        success = decode_stack(b"[]")
        for kind in Kind:
            if kind == Kind.OK:
                continue
            with self.subTest(kind=kind):
                failure = Outcome(kind)
                self.assertEqual(compare(failure, failure), "both_failed")
                self.assertEqual(compare(failure, success), "oracle_failed")
                self.assertEqual(compare(success, failure), "target_failed")


class Warp10TransportTests(OfflineTestCase):
    """Check the public oracle transport and deadline ownership."""

    def test_http_posts_exact_source_and_optional_bearer(self) -> None:
        """POST to public exec without mutations."""
        with oracle_server(b'[1.0,{"a":true}]') as (url, requests):
            result = OracleClient(url, 1, "fixture-bearer").execute("1")
        self.assertEqual(result.kind, Kind.OK)
        self.assertEqual(result.status, 200)
        self.assertEqual(
            requests, [("/api/v0/exec", b"1", "Bearer fixture-bearer")]
        )
        self.assertNotIn("fixture-bearer", json.dumps(result.report()))

    def test_http_rejections_and_redirects_hide_bodies(self) -> None:
        """Error statuses are retained, never followed or retried."""
        for status in (301, 400, 401, 413, 429, 500, 503):
            with self.subTest(status=status):
                with oracle_server(b"sensitive source sentinel", status) as (
                    url,
                    requests,
                ):
                    result = OracleClient(url, 1).execute("1")
                self.assertEqual(result.kind, Kind.HTTP_ERROR)
                self.assertEqual(result.status, status)
                self.assertEqual(len(requests), 1, "no redirect or retry")
                self.assertNotIn("sensitive", json.dumps(result.report()))

    def test_http_200_error_header_does_not_pass(self) -> None:
        """Never ignore an explicit WarpScript error header."""
        with oracle_server(b"[]", error_header="sensitive source") as (url, _):
            result = OracleClient(url, 1).execute("1")
        self.assertEqual(result.kind, Kind.HTTP_ERROR)
        self.assertNotIn("sensitive", json.dumps(result.report()))

    def test_http_invalid_and_oversized_success(self) -> None:
        """Do not equate HTTP 200 with a valid exec answer."""
        for body, kind in (
            (b"[] incomplete", Kind.INVALID_JSON),
            (b"x" * (MAX_RESPONSE + 1), Kind.OUTPUT_LIMIT),
        ):
            with self.subTest(kind=kind), oracle_server(body) as (url, _):
                self.assertEqual(OracleClient(url, 1).execute("1").kind, kind)

    def test_http_refused_connection_is_typed(self) -> None:
        """Retain transport class/errno, not exception text."""
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
            result = OracleClient(f"http://127.0.0.1:{port}", 0.2).execute("1")
        self.assertEqual(result.kind, Kind.NETWORK_ERROR)
        self.assertEqual(result.error_type, "ConnectionRefusedError")
        self.assertEqual(result.errno, errno.ECONNREFUSED)

    def test_http_deadline_interrupts_slow_headers_and_joins_timer(
        self,
    ) -> None:
        """Enforce wall deadlines against slow-drip responses."""
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            listener.settimeout(2)
            port = listener.getsockname()[1]
            stop = threading.Event()
            peer_errors: list[OSError] = []

            def drip() -> None:
                try:
                    connection, _ = listener.accept()
                    with connection:
                        drip_response(connection, stop)
                except OSError as error:
                    peer_errors.append(error)

            peer = threading.Thread(target=drip)
            peer.start()
            before = time.monotonic()
            try:
                with mock.patch(
                    "threading.Timer", wraps=threading.Timer
                ) as timers:
                    result = OracleClient(
                        f"http://127.0.0.1:{port}", 0.08
                    ).execute("1")
                elapsed = time.monotonic() - before
            finally:
                stop.set()
                peer.join(timeout=2)
            self.assertFalse(peer.is_alive(), "slow peer must be joined")
            self.assertEqual(peer_errors, [], "fixture peer must not fail")
            self.assertEqual(timers.call_count, 1, "one owned deadline timer")
            self.assertEqual(result.kind, Kind.TIMEOUT)
            self.assertLess(
                elapsed, 1, "slow headers must not extend deadline"
            )

    def test_http_transport_exception_is_closed_and_sanitized(self) -> None:
        """Keep protocol exceptions typed without source text."""
        connection = mock.MagicMock()
        connection.request.side_effect = http.client.BadStatusLine("sensitive")
        client = OracleClient("https://127.0.0.1", 1)
        with mock.patch.object(
            http.client, "HTTPSConnection", return_value=connection
        ):
            result = client.execute("1")
        self.assertEqual(result.kind, Kind.NETWORK_ERROR)
        self.assertEqual(result.error_type, "BadStatusLine")
        connection.close.assert_called_once()
        self.assertNotIn("sensitive", json.dumps(result.report()))

    def test_request_bound_precedes_network_and_process(self) -> None:
        """Reject oversized source before any operation."""
        for client in (
            OracleClient("http://127.0.0.1", 1),
            EvalClient(Path("missing"), 1),
        ):
            with (
                self.subTest(client=type(client).__name__),
                self.assertRaises(ValueError),
            ):
                client.execute("x" * (MAX_SCRIPT + 1))


class Warp10ExecutionTests(OfflineTestCase):
    """Check managed eval children and lane CLI reports."""

    def test_eval_uses_stdin_and_isolates_environment(self) -> None:
        """Isolate child configuration and credentials."""
        source = (
            "import json,os,sys\n"
            "print(json.dumps([sys.argv[1:],sys.stdin.read(),sorted(os.environ)]))"
        )
        with (
            executable(source) as binary,
            mock.patch.dict(
                os.environ,
                {
                    "INFLUXFTL_CONFIG": "unreadable-sentinel",
                    TOKEN_ENV: "fixture-bearer",
                },
            ),
        ):
            result = EvalClient(binary, 2).execute("1 2 +")
        self.assertEqual(result.kind, Kind.OK)
        self.assertIsNotNone(result.stack_json)
        contents = json.loads(result.stack_json or "null")
        self.assertEqual(
            contents[0], ["eval", "-"], "source never enters argv"
        )
        self.assertEqual(
            contents[1], "1 2 +", "source must be delivered on stdin"
        )
        self.assertNotIn("INFLUXFTL_CONFIG", contents[2])
        self.assertNotIn(TOKEN_ENV, contents[2])

    def test_eval_timeout_kills_and_reaps_real_child(self) -> None:
        """Kill and reap the real child on timeout."""
        with executable("import time\ntime.sleep(60)") as binary:
            real_popen = subprocess.Popen
            children: list[subprocess.Popen[bytes]] = []

            def spawn(
                argv: list[str],
                *,
                stdin: int,
                stdout: int,
                stderr: int,
                env: dict[str, str],
            ) -> subprocess.Popen[bytes]:
                # Same fixed executable argv as the driver; no shell.
                child = real_popen(
                    argv, stdin=stdin, stdout=stdout, stderr=stderr, env=env
                )
                children.append(child)
                return child

            with mock.patch.object(subprocess, "Popen", side_effect=spawn):
                result = EvalClient(binary, 0.05).execute("1")
        self.assertEqual(result.kind, Kind.TIMEOUT)
        self.assertEqual(len(children), 1)
        self.assertIsNotNone(
            children[0].poll(), "timed-out child must be reaped"
        )
        self.assertIsNotNone(result.returncode)

    def test_eval_pipe_failure_is_not_a_spawn_failure(self) -> None:
        """Keep child I/O errors typed and reap the launched child."""
        child = mock.MagicMock()
        child.__enter__.return_value = child
        child.returncode = -9
        child.poll.return_value = -9
        child.communicate.side_effect = BrokenPipeError(
            errno.EPIPE, "sensitive fixture message"
        )
        with mock.patch.object(subprocess, "Popen", return_value=child):
            result = EvalClient(Path("unused"), 1).execute("1")
        self.assertEqual(result.kind, Kind.PROCESS_ERROR)
        self.assertEqual(result.error_type, "BrokenPipeError")
        self.assertEqual(result.errno, errno.EPIPE)
        child.kill.assert_called_once()
        child.wait.assert_called_once()
        self.assertNotIn("sensitive", json.dumps(result.report()))

    def test_eval_interruption_reaps_child_and_propagates(self) -> None:
        """Do not leave an eval child alive on caller interruption."""
        child = mock.MagicMock()
        child.__enter__.return_value = child
        child.poll.return_value = None
        child.communicate.side_effect = KeyboardInterrupt
        with (
            mock.patch.object(subprocess, "Popen", return_value=child),
            self.assertRaises(KeyboardInterrupt),
        ):
            EvalClient(Path("unused"), 1).execute("1")
        child.kill.assert_called_once()
        child.wait.assert_called_once()

    def test_eval_exit_failure_is_not_a_json_success(self) -> None:
        """Never accept a failed interpreter's stdout."""
        with executable(
            "import sys\nprint('[1]')\n"
            "sys.stderr.write('sensitive source')\nsys.exit(7)"
        ) as binary:
            result = EvalClient(binary, 2).execute("1")
        self.assertEqual(result.kind, Kind.PROCESS_ERROR)
        self.assertEqual(result.returncode, 7)
        self.assertIsNotNone(result.diagnostic_sha256)
        self.assertNotIn("sensitive", json.dumps(result.report()))
        self.assertIsNone(result.stack_json)

    def test_eval_invalid_and_oversized_success(self) -> None:
        """Validate JSON even after a successful process exit."""
        for source, kind in (
            ("print('not json')", Kind.INVALID_JSON),
            (f"print('x' * {MAX_RESPONSE + 1})", Kind.OUTPUT_LIMIT),
        ):
            with self.subTest(kind=kind), executable(source) as binary:
                self.assertEqual(EvalClient(binary, 2).execute("1").kind, kind)

    def test_eval_missing_binary_is_typed(self) -> None:
        """Retain OS classification of spawn failures."""
        with tempfile.TemporaryDirectory() as directory:
            result = EvalClient(Path(directory) / "missing", 1).execute("1")
        self.assertEqual(result.kind, Kind.SPAWN_ERROR)
        self.assertEqual(result.error_type, "FileNotFoundError")
        self.assertEqual(result.errno, errno.ENOENT)

    def test_main_reports_live_evidence_without_source(self) -> None:
        """Compare a real fixture request with a real child."""
        with (
            oracle_server(b"[1.0]") as (url, requests),
            executable("print('[1]')") as binary,
            mock.patch("sys.stdout", new_callable=io.StringIO) as output,
            mock.patch("sys.stderr", new_callable=io.StringIO),
            mock.patch.dict(os.environ, {TOKEN_ENV: ""}),
        ):
            code = main(
                [
                    "--oracle-url",
                    url,
                    "--binary",
                    str(binary),
                    "--case",
                    "numeric.large_integer",
                ]
            )
        report = json.loads(output.getvalue())
        self.assertEqual(code, 0)
        self.assertEqual(report["matches"], 1)
        self.assertEqual(report["differences"], 0)
        self.assertTrue(report["identity_ok"])
        self.assertEqual(
            len(requests), 2, "REV must precede the selected case"
        )
        self.assertIn("target_binary_sha256", report)
        self.assertNotIn(
            CASES[2].script, output.getvalue(), "reports omit source"
        )

    def test_main_mismatch_and_both_failures_exit_nonzero(self) -> None:
        """Exit nonzero for mismatches and equal failures."""
        for body, source, verdict in (
            (b"[2]", "print('[1]')", "mismatch"),
            (b"invalid", "print('invalid')", "both_failed"),
            (b"[1]", "raise SystemExit(3)", "target_failed"),
        ):
            with (
                self.subTest(verdict=verdict),
                oracle_server(body) as (url, _),
                executable(source) as binary,
                mock.patch("sys.stdout", new_callable=io.StringIO) as output,
                mock.patch("sys.stderr", new_callable=io.StringIO),
            ):
                code = main(
                    [
                        "--oracle-url",
                        url,
                        "--binary",
                        str(binary),
                        "--case",
                        "stack.order",
                    ]
                )
            self.assertEqual(code, 1)
            report = json.loads(output.getvalue())
            self.assertEqual(report["cases"][0]["verdict"], verdict)
            self.assertEqual(report["matches"], 0)

    def test_wrong_identity_stops_before_eval(self) -> None:
        """Stop immediately on the wrong oracle version."""
        connection = mock.MagicMock()
        response = connection.getresponse.return_value
        response.read.return_value = b'["3.4.0"]'
        response.status = 200
        response.getheader.return_value = None
        with (
            mock.patch.object(
                http.client, "HTTPConnection", return_value=connection
            ),
            mock.patch.object(subprocess, "Popen") as children,
            mock.patch("sys.stdout", new_callable=io.StringIO) as output,
            mock.patch("sys.stderr", new_callable=io.StringIO),
        ):
            code = main(
                [
                    "--oracle-url",
                    "http://127.0.0.1",
                    "--binary",
                    sys.executable,
                ]
            )
        self.assertEqual(code, 2)
        children.assert_not_called()
        self.assertEqual(json.loads(output.getvalue())["cases"], [])
        self.assertEqual(connection.request.call_count, 1)

    def test_setup_error_hides_environment_values(self) -> None:
        """Hide invalid bearers in setup diagnostics."""
        with (
            mock.patch.dict(os.environ, {TOKEN_ENV: "fixture-bearer\n"}),
            mock.patch("sys.stderr", new_callable=io.StringIO) as errors,
        ):
            code = main(["--oracle-url", "http://127.0.0.1"])
        self.assertEqual(code, 2)
        self.assertNotIn("fixture-bearer", errors.getvalue())

    def test_report_redacts_reflected_environment_bearer(self) -> None:
        """Redact reflected bearers even on HTTP success."""
        with (
            oracle_server(b'["fixture-bearer"]') as (url, _),
            executable("print('[1]')") as binary,
            mock.patch.dict(os.environ, {TOKEN_ENV: "fixture-bearer"}),
            mock.patch("sys.stdout", new_callable=io.StringIO) as output,
            mock.patch("sys.stderr", new_callable=io.StringIO),
        ):
            code = main(
                [
                    "--oracle-url",
                    url,
                    "--binary",
                    str(binary),
                    "--case",
                    "stack.order",
                ]
            )
        self.assertEqual(code, 1)
        self.assertNotIn("fixture-bearer", output.getvalue())
        self.assertIn("[REDACTED]", output.getvalue())

    def test_redaction_handles_json_escaping(self) -> None:
        """Redact literal and JSON-escaped forms."""
        sentinel = 'fixture"\\bearer'
        result = redact(sentinel + json.dumps(sentinel), sentinel)
        self.assertNotIn(sentinel, result)
        self.assertNotIn(json.dumps(sentinel)[1:-1], result)
        self.assertEqual(redact("unchanged", ""), "unchanged")

    def test_reflected_quote_bearer_preserves_report_json(self) -> None:
        """Redact values without corrupting JSON punctuation."""
        with (
            oracle_server(b'["value"]') as (url, _),
            executable("print('[1]')") as binary,
            mock.patch.dict(os.environ, {TOKEN_ENV: '"'}),
            mock.patch("sys.stdout", new_callable=io.StringIO) as output,
            mock.patch("sys.stderr", new_callable=io.StringIO),
        ):
            code = main(
                [
                    "--oracle-url",
                    url,
                    "--binary",
                    str(binary),
                    "--case",
                    "stack.order",
                ]
            )
        report = json.loads(output.getvalue())
        self.assertEqual(code, 1)
        self.assertIn("[REDACTED]", report["cases"][0]["oracle"]["stack_json"])


if __name__ == "__main__":
    unittest.main()
