#!/usr/bin/env python3
"""Destructive, bounded Core 3.12.3 contract probes; stdlib only.

See docs/INFLUXDB3_COMPATIBILITY.md for usage and observed contracts.
No database is deleted. Only this invocation's generated reuse table is dropped.
"""

import argparse
import datetime
import hashlib
import http.client
import ipaddress
import json
import math
import os
import re
import sys
import time
import uuid
from urllib.parse import urlencode, urlsplit

VERSION = "3.12.3"
IMAGE_DIGEST = "sha256:9788c9100e0b53a6510214f8891648a6e71b7e088810ba4aa7fda89e0cfc6004"
MAX_BODY = 2 * 1024 * 1024
OVERSIZE_BODY = 10 * 1024 * 1024 + 1
MAX_RESPONSE = 128 * 1024


class ContractError(Exception):
    """A failed contract, not an interpreter assertion (also works under -O)."""


def require(condition, message):
    if not condition:
        raise ContractError(message)


def validate_target(url, database):
    parsed = urlsplit(url)
    if (parsed.scheme not in ("http", "https") or not parsed.hostname
            or parsed.username is not None or parsed.password is not None
            or parsed.path not in ("", "/") or parsed.query or parsed.fragment):
        raise ValueError("URL must be an http(s) loopback origin, without credentials or query")
    try:
        loopback = ipaddress.ip_address(parsed.hostname).is_loopback
        port = parsed.port
    except ValueError:
        raise ValueError("URL must use a numeric loopback IP and a valid port") from None
    if not loopback or (port is not None and port == 0):
        raise ValueError("only numeric loopback targets with a valid port are permitted")
    if not re.fullmatch(r"influxftl_contract(?:_[a-z0-9_]{1,32})?", database):
        raise ValueError("database must be influxftl_contract or influxftl_contract_<safe suffix>")
    return parsed


def lp_string(value):
    # Preserve literal LF/CR inside quotes; do not turn them into the letters \\n/\\r.
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def redact(text, token):
    if token:
        text = text.replace(token, "[REDACTED]")
        text = text.replace(json.dumps(token)[1:-1], "[REDACTED]")
    return text


class Client:
    def __init__(self, url, database, token="", timeout=5.0):
        self.origin = validate_target(url, database)
        if "\r" in token or "\n" in token:
            raise ValueError("auth token must not contain HTTP line breaks")
        self.database = database
        self.token = token
        self.timeout = timeout
        self.requests = []

    def request(self, method, path, body=b"", content_type=None, oversized=False):
        require(len(body) <= (OVERSIZE_BODY if oversized else MAX_BODY), "request exceeds probe bound")
        connection_type = (http.client.HTTPSConnection if self.origin.scheme == "https"
                           else http.client.HTTPConnection)
        connection = connection_type(self.origin.hostname, self.origin.port, timeout=self.timeout)
        headers = {}
        if content_type:
            headers["Content-Type"] = content_type
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        entry = {"method": method, "path": path, "request_bytes": len(body),
                 "request_sha256": hashlib.sha256(body).hexdigest()}
        if body and len(body) <= 2048:
            entry["request_body"] = body.decode("utf-8")
        self.requests.append(entry)
        try:
            # http.client neither follows redirects nor consults proxy/netrc settings.
            connection.request(method, path, body=body, headers=headers)
            response = connection.getresponse()
            raw = response.read(MAX_RESPONSE + 1)
            entry.update(status=response.status,
                         response_body=redact(raw[:MAX_RESPONSE].decode("utf-8", "replace"), self.token),
                         response_truncated=len(raw) > MAX_RESPONSE,
                         headers={key.lower(): value for key, value in response.getheaders()
                                  if key.lower() in ("x-influxdb-version", "x-influxdb-build",
                                                     "content-type", "retry-after")})
            require(len(raw) <= MAX_RESPONSE, "response exceeds probe bound")
            return response.status, entry["response_body"]
        except (OSError, http.client.HTTPException) as error:
            entry["error"] = redact(str(error), self.token)
            raise ContractError("HTTP transport failed: " + entry["error"]) from None
        finally:
            connection.close()

    def query_raw(self, sql):
        body = json.dumps({"db": self.database, "q": sql, "format": "json"}).encode()
        return self.request("POST", "/api/v3/query_sql", body, "application/json")

    def query(self, sql):
        status, body = self.query_raw(sql)
        require(status == 200, f"SQL returned {status}: {body}")
        rows = json.loads(body)
        require(isinstance(rows, list) and all(isinstance(row, dict) for row in rows),
                "format=json must be an array of objects")
        return rows

    def write(self, lines, partial="false", oversized=False):
        params = {"db": self.database, "precision": "nanosecond"}
        if partial is not None:
            params["accept_partial"] = partial
        return self.request("POST", "/api/v3/write_lp?" + urlencode(params),
                            lines.encode(), "text/plain; charset=utf-8", oversized)


class Probe:
    def __init__(self, client, probe_413=False):
        self.client = client
        self.probe_413 = probe_413
        self.prefix = "contract_" + uuid.uuid4().hex
        self.tick = time.time_ns() // 1000 * 1000
        self.tables = set()
        self.checks = []

    def table(self, suffix):
        name = self.prefix + "_" + suffix
        self.tables.add(name)
        return name

    def write_ok(self, lines):
        status, body = self.client.write(lines)
        require(status == 204, f"write returned {status}: {body}")

    def rows(self, table, columns="*", where=""):
        require(table in self.tables, "query outside this run's table set")
        return self.client.query(f'SELECT {columns} FROM "{table}" {where} ORDER BY time')

    def check(self, name, operation):
        try:
            evidence = operation()
            entry = {"name": name, "status": "pass", "evidence": evidence}
        except (ContractError, ValueError, KeyError, TypeError) as error:
            entry = {"name": name, "status": "fail", "error": str(error)}
        self.checks.append(entry)
        print(f"{entry['status'].upper()}: {name}", file=sys.stderr)
        if entry["status"] == "fail":
            print(entry["error"], file=sys.stderr)
        return entry["status"] == "pass"

    def skip(self, name, reason):
        self.checks.append({"name": name, "status": "skip", "reason": reason})

    def identity(self):
        status, body = self.client.request("GET", "/ping")
        require(status == 200, f"/ping returned {status}")
        info = json.loads(body)
        require(info["product_name"] == "InfluxDB 3 Core" and info["version"] == VERSION,
                "probe contracts are pinned to InfluxDB 3 Core " + VERSION)
        return info

    def bootstrap(self):
        status, body = self.client.query_raw("SELECT 1 AS ready")
        require(status in (200, 404), f"database preflight returned {status}: {body}")
        if status == 404:
            require("database" in body.lower() and "not found" in body.lower(),
                    "404 must identify a missing database, not a missing route")
        table = self.table("bootstrap")
        self.write_ok(f'{table},series=contract value_l=1i {self.tick}')
        require(self.rows(table, "value_l") == [{"value_l": 1}], "first write not readable")
        if status == 200:
            self.skip("database_auto_create", "dedicated database already existed; no extra database allocated")
        else:
            self.checks.append({"name": "database_auto_create", "status": "pass",
                                "evidence": {"before_write_status": status, "after_write_status": 200}})
        return {"database_existed": status == 200, "table": table}

    def strings(self):
        table = self.table("strings")
        values = ["plain", "LF\nafter", "CR\rafter", "CRLF\r\nafter",
                  'quote " slash \\ then LF\n and CR\r end',
                  'literal \\n and \\r; trailing slash \\', '\\"\n\r"\\']
        lines = [f'{table},series=contract value_type="s",value_s={lp_string(value)} {self.tick + i}'
                 for i, value in enumerate(values)]
        self.write_ok("\n".join(lines))
        rows = self.rows(table, "value_s")
        require(rows == [{"value_s": value} for value in values], f"string roundtrip mismatch: {rows!r}")
        return {"values": values, "rows": rows, "physical_lf_count": "\n".join(lines).count("\n")}

    def duplicates(self, separate):
        table = self.table("separate" if separate else "batch_duplicates")
        fields = ['value_type="l",value_l=1i,hhcode=10i,elevation=100i',
                  'value_type="s",value_s="middle",hhcode=20i,elevation=200i',
                  'value_type="l",value_l=3i,hhcode=30i,elevation=300i']
        lines = [f"{table},series=contract {field} {self.tick}" for field in fields]
        observations = []
        if separate:
            for index, line in enumerate(lines):
                self.write_ok(line)
                rows = self.rows(table)
                require(len(rows) == 1, f"separate write {index + 1}: expected one deduped row")
                row = rows[0]
                expected = {"value_type": "s" if index == 1 else "l",
                            "value_l": 1 if index < 2 else 3,
                            "hhcode": (index + 1) * 10, "elevation": (index + 1) * 100}
                if index > 0:
                    expected["value_s"] = "middle"
                require(all(row.get(key) == value for key, value in expected.items()),
                        f"separate write {index + 1}: {row!r} != {expected!r}")
                observations.append(rows)
        else:
            self.write_ok("\n".join(lines))
        rows = self.rows(table)
        expected = {"value_type": "l", "value_l": 3, "value_s": "middle", "hhcode": 30, "elevation": 300}
        require(len(rows) == 1 and all(rows[0].get(k) == v for k, v in expected.items()),
                f"same-tick merge mismatch: {rows!r}")
        if separate:
            self.write_ok(lines[-1])
            require(self.rows(table) == rows, "identical request replay changed the merged point")
        filtered = self.rows(table, where="WHERE value_type = 's'")
        require(filtered == [], f"old type marker remained visible to WHERE: {filtered!r}")
        # Tags, unlike fields, are part of the point identity.
        self.write_ok(f'{table},series=other value_type="l",value_l=4i {self.tick}')
        require(len(self.rows(table)) == 2, "different tags must keep a separate row at the same tick")
        return {"final_same_tags": rows, "old_type_filter": filtered,
                "after_each_separate_request": observations, "identical_retry_checked": separate,
                "different_tags_row_count": 2}

    def nulls(self):
        table = self.table("nulls")
        self.write_ok(f'{table},series=contract value_type="l",value_l=7i {self.tick}\n'
                      f'{table},series=contract value_type="s",value_s="seven" {self.tick + 1}')
        rows = self.rows(table, "value_type, value_l, value_s")
        expected = [{"value_type": "l", "value_l": 7},
                    {"value_type": "s", "value_s": "seven"}]
        require(rows == expected, f"format=json must omit null-valued keys on Core 3.12.3: {rows!r}")
        return {"rows": rows, "null_representation": "key omitted, not explicit JSON null"}

    def old_data(self):
        table = self.table("history")
        day = 24 * 60 * 60 * 1_000_000_000
        ages = [7, 4, 0]
        self.write_ok("\n".join(f'{table},series=contract age_days={age}i {self.tick - age * day}'
                                for age in ages))
        unbounded = self.rows(table, "age_days")
        bounded = self.rows(table, "age_days", "WHERE time >= now() - INTERVAL '8 days'")
        expected = [{"age_days": age} for age in ages]
        require(unbounded == expected and bounded == expected,
                f"unbounded/8-day reads lost >72h data: {unbounded!r}; {bounded!r}")
        return {"unbounded": unbounded, "bounded_8_days": bounded,
                "scope": "fresh memory-only process; not persisted/compacted history"}

    def delete_reuse(self):
        table = self.table("reuse")
        self.write_ok(f'{table},series=contract value_l=1i {self.tick}')
        # The one DELETE path is guarded independently of caller-provided database names.
        require(table in self.tables and table == self.prefix + "_reuse", "refusing unowned DELETE")
        path = "/api/v3/configure/table?" + urlencode({"db": self.client.database, "table": table})
        status, body = self.client.request("DELETE", path)
        require(status == 200, f"table delete returned {status}: {body}")
        status, body = self.client.query_raw(f'SELECT * FROM "{table}"')
        require(status == 400 and "not found" in body.lower(),
                f"deleted original name must return a 400 table-not-found error: {status}: {body}")
        catalog = self.client.query("SELECT table_name FROM information_schema.tables "
                                    f"WHERE table_name LIKE '{self.prefix}%' ORDER BY table_name")
        renamed = [row["table_name"] for row in catalog if row["table_name"].startswith(table + "-")]
        require(len(renamed) == 1, f"expected one renamed deleted-table catalog entry: {catalog!r}")
        self.write_ok(f'{table},series=contract value_l=2i {self.tick + 1}')
        rows = self.rows(table, "value_l")
        require(rows == [{"value_l": 2}], f"reusing deleted table name resurrected old data: {rows!r}")
        return {"delete_status": 200, "read_deleted_status": status,
                "renamed_catalog_entries": renamed, "recreated_rows": rows}

    def partial(self, policy, invalid_kind):
        suffix = "default" if policy is None else policy
        table = self.table("partial_" + suffix + "_" + invalid_kind)
        self.write_ok(f'{table},series=contract value_l=1i {self.tick}')
        invalid = ("not valid line protocol" if invalid_kind == "parse" else
                   f'{table},series=contract value_l="wrong_type" {self.tick + 2}')
        batch = f'{table},series=contract value_l=2i {self.tick + 1}\n{invalid}'
        status, body = self.client.write(batch, partial=policy)
        require(status == 400, f"invalid/partial write must return 400 on Core 3.12.3: {status}: {body}")
        rows = self.rows(table, "value_l")
        expected = [{"value_l": 1}] if policy == "false" else [{"value_l": 1}, {"value_l": 2}]
        require(rows == expected, f"accept_partial={policy}: expected {expected!r}, got {rows!r}; {body}")
        return {"accept_partial": "omitted" if policy is None else policy,
                "invalid_kind": invalid_kind, "error_status": status, "error_body": body, "rows": rows}

    def batches(self):
        table = self.table("batches")
        evidence = []
        offset = 0
        for count in (1, 100, 10000):
            lines = "\n".join(f'{table},series=contract value_l={i}i {self.tick + offset + i}'
                              for i in range(count))
            self.write_ok(lines)
            offset += count
            rows = self.client.query(f'SELECT COUNT(*) AS n FROM "{table}"')
            require(rows == [{"n": offset}], f"batch lost data: {rows!r}")
            evidence.append({"lines": count, "bytes": len(lines.encode()), "status": 204,
                             "cumulative_rows": offset})
        return {"batches": evidence, "maximum_limit_discovered": False}

    def oversize(self):
        # Comments only: if a differently configured server accepts this, it stores no points.
        body = "#" + " " * (OVERSIZE_BODY - 2) + "\n"
        status, response = self.client.write(body, oversized=True)
        require(status == 413, f"10 MiB + 1 request expected 413, got {status}: {response}")
        return {"request_bytes": len(body), "status": status, "response_body": response}

    def run(self):
        if not self.check("core_identity", self.identity):
            return
        if not self.check("dedicated_database_bootstrap", self.bootstrap):
            return
        self.check("quoted_lf_cr_quotes_backslashes", self.strings)
        self.check("same_tick_single_request", lambda: self.duplicates(False))
        self.check("same_tick_separate_requests", lambda: self.duplicates(True))
        self.check("format_json_nulls", self.nulls)
        self.check("older_than_72h_unbounded", self.old_data)
        self.check("deleted_table_name_reuse", self.delete_reuse)
        for invalid_kind in ("parse", "schema"):
            for policy in ("false", "true", None):
                self.check(f"partial_{policy or 'default'}_{invalid_kind}",
                           lambda p=policy, k=invalid_kind: self.partial(p, k))
        self.check("bounded_batch_sizes", self.batches)
        if self.probe_413:
            self.check("oversize_413", self.oversize)
        else:
            self.skip("oversize_413", "opt in with --probe-413: one comment-only 10 MiB + 1 request")
        self.skip("rate_limit_429", "no load/fault injection against live server; offline tests cover status capture")


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", help="explicit numeric-loopback http(s) origin")
    parser.add_argument("--database", help="dedicated influxftl_contract[_suffix] database")
    parser.add_argument("--disposable", action="store_true", help="acknowledge writes and one owned table DELETE")
    parser.add_argument("--probe-413", action="store_true", help="send one comment-only 10 MiB + 1 request")
    parser.add_argument("--timeout", type=float, default=5.0, help="per-request timeout in seconds (0 < t <= 30)")
    args = parser.parse_args(argv)
    if not args.url or not args.database or not args.disposable:
        parser.error("live probes require --url, --database and --disposable; target MUST be disposable")
    try:
        validate_target(args.url, args.database)
    except ValueError as error:
        parser.error(str(error))
    if not math.isfinite(args.timeout) or not 0 < args.timeout <= 30:
        parser.error("--timeout must be finite and greater than 0, at most 30 seconds")
    return args


def main(argv=None):
    args = arguments(argv)

    print("WARNING: DESTRUCTIVE DISPOSABLE TARGET ONLY. Writes persist until fixture teardown; "
          "one run-owned table will be DELETEd. Never use a user database.", file=sys.stderr)
    token = os.environ.get("INFLUXDB3_AUTH_TOKEN", "")
    try:
        client = Client(args.url, args.database, token, args.timeout)
        probe = Probe(client, args.probe_413)
        probe.run()
        failures = sum(check["status"] == "fail" for check in probe.checks)
        report = {"started_tick_ns": probe.tick,
                  "recorded_at_utc": datetime.datetime.now(datetime.UTC).isoformat(),
                  "url": args.url, "database": args.database, "table_prefix": probe.prefix,
                  "auth": "env bearer [REDACTED]" if token else "none",
                  "expected_image_digest_operator_supplied_not_http_verified": IMAGE_DIGEST,
                  "checks": probe.checks, "failures": failures, "http": client.requests}
        print(redact(json.dumps(report, indent=2, ensure_ascii=True), token))
        return 1 if failures else 0
    except (ContractError, ValueError) as error:
        print(redact(str(error), token), file=sys.stderr)
        return 1



if __name__ == "__main__":
    sys.exit(main())
