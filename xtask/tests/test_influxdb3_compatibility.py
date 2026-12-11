"""Offline tests for the standalone Core compatibility probe's public API."""

import http.client
import json
import unittest
from unittest import mock

from xtask.influxdb3_compatibility import (
    MAX_BODY,
    MAX_RESPONSE,
    Client,
    ContractError,
    Probe,
    arguments,
    lp_string,
    redact,
    require,
    validate_target,
)


class InfluxDB3CompatibilityTests(unittest.TestCase):
    def test_target_guards(self):
        for url in ("http://127.0.0.1:18181", "http://[::1]:18181/"):
            validate_target(url, "influxftl_contract")
        for url in ("http://example.com", "http://localhost", "http://10.0.0.1", "file:///tmp/a",
                    "http://secret@127.0.0.1", "http://127.0.0.1/x", "http://127.0.0.1?token=secret",
                    "http://127.0.0.1/#x", "http://127.0.0.1:0", "http://127.0.0.1:99999"):
            with self.subTest(url=url), self.assertRaises(ValueError):
                validate_target(url, "influxftl_contract")
        for database in ("warp", "influxftl_contractprod", "influxftl_contract_", "influxftl_contract_;DROP"):
            with self.subTest(database=database), self.assertRaises(ValueError):
                validate_target("http://127.0.0.1", database)
        validate_target("http://127.0.0.1", "influxftl_contract_test")

    def test_explicit_cli_and_timeout(self):
        base = ["--url", "http://127.0.0.1", "--database", "influxftl_contract", "--disposable"]
        for argv in ([], ["--url", "http://127.0.0.1", "--database", "influxftl_contract"],
                     base + ["--self-test"]):
            with mock.patch("sys.stderr"), self.assertRaises(SystemExit) as error:
                arguments(argv)
            self.assertEqual(error.exception.code, 2)
        for timeout in ("0", "-1", "nan", "inf", "31"):
            with mock.patch("sys.stderr"), self.assertRaises(SystemExit):
                arguments(base + ["--timeout", timeout])
        self.assertEqual(arguments(base).timeout, 5.0)

    def test_lp_escaping_preserves_literal_controls(self):
        self.assertEqual(lp_string('a"b\\c\n\r'), '"a\\"b\\\\c\n\r"')
        self.assertEqual(lp_string("\\n"), '"\\\\n"')

    def test_runtime_contract_not_assert_statement(self):
        with self.assertRaises(ContractError):
            require(False, "failure")

    def test_redaction(self):
        token = 'secret"\\value'
        text = token + " " + json.dumps(token)
        result = redact(text, token)
        self.assertNotIn(token, result)
        self.assertNotIn(json.dumps(token)[1:-1], result)

    def test_token_header_injection_refused(self):
        with self.assertRaises(ValueError):
            Client("http://127.0.0.1", "influxftl_contract", "secret\r\nHeader: bad")

    def fake_request(self, status, body, headers=None):
        connection = mock.MagicMock()
        response = connection.getresponse.return_value
        response.status = status
        response.read.return_value = body
        response.getheaders.return_value = headers or []
        return connection

    def test_error_statuses_captured_without_retry_or_redirect(self):
        for status in (301, 400, 401, 413, 422, 429, 503):
            with self.subTest(status=status):
                connection = self.fake_request(status, b"error secret", [("Retry-After", "1")])
                client = Client("http://127.0.0.1", "influxftl_contract", "secret")
                with mock.patch.object(http.client, "HTTPConnection", return_value=connection):
                    self.assertEqual(client.write("line"), (status, "error [REDACTED]"))
                connection.request.assert_called_once()
                connection.close.assert_called_once()
                self.assertEqual(client.requests[0]["status"], status)
                self.assertEqual(client.requests[0]["headers"], {"retry-after": "1"})
                self.assertNotIn("secret", json.dumps(client.requests))
                self.assertIn("accept_partial=false", connection.request.call_args.args[1])

    def test_transport_failure_redacted_and_closed(self):
        connection = mock.MagicMock()
        connection.request.side_effect = OSError("secret unavailable")
        client = Client("http://127.0.0.1", "influxftl_contract", "secret")
        with (mock.patch.object(http.client, "HTTPConnection", return_value=connection),
              self.assertRaisesRegex(ContractError, r"\[REDACTED\] unavailable")):
            client.write("line")
        connection.close.assert_called_once()
        self.assertNotIn("secret", json.dumps(client.requests))

    def test_response_and_request_bounds(self):
        connection = self.fake_request(200, b"x" * (MAX_RESPONSE + 1))
        client = Client("http://127.0.0.1", "influxftl_contract")
        with (mock.patch.object(http.client, "HTTPConnection", return_value=connection),
              self.assertRaisesRegex(ContractError, "response exceeds")):
            client.query("SELECT 1")
        connection.close.assert_called_once()
        with self.assertRaisesRegex(ContractError, "request exceeds"):
            client.write("x" * (MAX_BODY + 1))

    def test_json_null_and_shape(self):
        client = Client("http://127.0.0.1", "influxftl_contract")
        with mock.patch.object(client, "query_raw", return_value=(200, '[{"value_s":null}]')):
            self.assertEqual(client.query("SELECT value_s"), [{"value_s": None}])
        for body in ('{"value_s":null}', '[1]', 'not json'):
            with (mock.patch.object(client, "query_raw", return_value=(200, body)),
                  self.assertRaises((ContractError, ValueError))):
                client.query("SELECT value_s")

    def test_unique_run_prefix_and_delete_scope(self):
        client = mock.Mock(database="influxftl_contract")
        first, second = Probe(client), Probe(client)
        self.assertNotEqual(first.prefix, second.prefix)
        with self.assertRaisesRegex(ContractError, "outside this run"):
            first.rows("user_table")
        client.query.assert_not_called()

    def test_null_omission_contract(self):
        client = mock.Mock()
        client.write.return_value = (204, "")
        client.query.return_value = [{"value_type": "l", "value_l": 7},
                                     {"value_type": "s", "value_s": "seven"}]
        self.assertEqual(Probe(client).nulls()["rows"], client.query.return_value)
        client.query.return_value = [{"value_type": "l", "value_l": 7, "value_s": None}]
        with self.assertRaises(ContractError):
            Probe(client).nulls()

    def test_duplicate_separate_requests_and_identical_replay(self):
        client = mock.Mock()
        client.write.return_value = (204, "")
        first = {"value_type": "l", "value_l": 1, "hhcode": 10, "elevation": 100}
        second = {"value_type": "s", "value_l": 1, "value_s": "middle", "hhcode": 20, "elevation": 200}
        final = {"value_type": "l", "value_l": 3, "value_s": "middle", "hhcode": 30, "elevation": 300}
        client.query.side_effect = [[first], [second], [final], [final], [final], [], [final, first]]
        evidence = Probe(client).duplicates(True)
        self.assertTrue(evidence["identical_retry_checked"])
        self.assertEqual(client.write.call_count, 5)
        self.assertEqual(client.write.call_args_list[2], client.write.call_args_list[3])

    def test_bootstrap_reuses_one_database(self):
        for exists in (False, True):
            client = mock.Mock()
            client.query_raw.return_value = ((200, "[]") if exists else (404, "database not found"))
            client.query.return_value = [{"value_l": 1}]
            client.write.return_value = (204, "")
            probe = Probe(client)
            self.assertEqual(probe.bootstrap()["database_existed"], exists)
            self.assertEqual(probe.checks[0]["status"], "skip" if exists else "pass")
            client.request.assert_not_called()
            client.write.assert_called_once()

    def test_version_mismatch_stops_before_database_access(self):
        client = mock.Mock()
        client.request.return_value = (200, '{"product_name":"InfluxDB 3 Core","version":"other"}')
        probe = Probe(client)
        with mock.patch("sys.stderr"):
            probe.run()
        self.assertEqual(probe.checks[0]["status"], "fail")
        client.write.assert_not_called()
        client.query_raw.assert_not_called()

    def test_check_records_failure_and_continues(self):
        probe = Probe(mock.Mock())
        with mock.patch("sys.stderr"):
            self.assertFalse(probe.check("bad", lambda: require(False, "expected")))
            self.assertTrue(probe.check("good", lambda: [1]))
        self.assertEqual([entry["status"] for entry in probe.checks], ["fail", "pass"])
