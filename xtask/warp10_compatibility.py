#!/usr/bin/env python3
"""Compare public WarpScript programs with live Warp 10 3.5.0.

Uses only the standard library. See docs/WARP10_COMPATIBILITY.md.
Scripts, bearers, child diagnostics and HTTP error bodies stay hidden.
An execution failure is never counted as a matching result.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import http
import http.client
import ipaddress
import json
import math
import os
import socket

# Fixed argv, no shell, and only an operator-selected executable.
import subprocess  # ruff: ignore[suspicious-subprocess-import]
import sys
import threading
import time
from dataclasses import dataclass, field, replace
from decimal import Decimal, InvalidOperation
from enum import StrEnum
from pathlib import Path
from urllib.parse import SplitResult, urlsplit

VERSION = "3.5.0"
MAX_RESPONSE = 128 * 1024
MAX_SCRIPT = 16 * 1024
MAX_TIMEOUT = 30.0
# S105: this is an environment variable name, never a credential.
# ruff: ignore[hardcoded-password-string]
TOKEN_ENV = "WARP10_ORACLE_BEARER_TOKEN"
DEFAULT_BINARY = Path(__file__).resolve().parents[1] / "target/debug/influxftl"


@dataclass(frozen=True, slots=True)
class Case:
    """A deterministic public program, without a stored answer."""

    name: str
    script: str = field(repr=False)


# Programs come from gts_parse_tests.rs and encoders_tests.rs.
# Only the live oracle, not their stored answers, supplies values.
CASES = (
    Case("stack.order", "1 'two' true NULL"),
    Case("numeric.long_wrap", "9223372036854775807 1 +"),
    Case("numeric.large_integer", "9007199254740993 9007199254740992 -"),
    Case("numeric.division_remainder", "-7 3 / -7 3 % 7 -3 %"),
    Case("numeric.signed_zero", "-0.0 TOSTRING 0.0 TOSTRING"),
    Case(
        "parsevalue.long_bounds",
        "'-9223372036854775808' PARSEVALUE "
        "'9223372036854775807' PARSEVALUE '+3' PARSEVALUE",
    ),
    Case(
        "parsevalue.decimal_scale",
        "'-1.50' PARSEVALUE DUP TYPEOF SWAP TOSTRING",
    ),
    Case(
        "parsevalue.double_cutoff",
        "'12345678901234.5' PARSEVALUE "
        "DUP TYPEOF SWAP TOSTRING '1e3' PARSEVALUE DUP TYPEOF SWAP TOSTRING",
    ),
    Case(
        "parsevalue.nonfinite",
        "'+NaN' PARSEVALUE TOSTRING '1.0E400' PARSEVALUE TOSTRING",
    ),
    Case(
        "parsevalue.booleans",
        "'T' PARSEVALUE 'false' PARSEVALUE 'TRUE' PARSEVALUE 'f' PARSEVALUE",
    ),
    Case(
        "parsevalue.unicode_plus",
        "\"'%C3%A9'\" PARSEVALUE \"'a+b'\" PARSEVALUE \"''\" PARSEVALUE",
    ),
    Case(
        "parsevalue.binary",
        "'hex:00ff' PARSEVALUE ->HEX "
        "'b64:-_8' PARSEVALUE ->HEX 'b64:A A=A' PARSEVALUE ->HEX",
    ),
    Case(
        "parsevalue.nested_encoder",
        "'[ 1 2 ]' PARSEVALUE ->HEX '[ [ 1 ] 2/[! 3 ] ]' PARSEVALUE ->HEX",
    ),
    Case(
        "parsevalue.extended_geo",
        "'HH:48.0:2.0' PARSEVALUE 'Q:1:0:0:0' PARSEVALUE",
    ),
    Case(
        "parse.continuation",
        "'1// a{x=1,y=2} 42%0A2// a{x=1,y=2} 43%0A=3// 44' PARSE",
    ),
    Case("parse.line_endings", "'1// a{} 1%0D%0A2// a{} 2%0D3// a{} 3' PARSE"),
    Case("parse.comments_trim", "'# comment%0A%0A  1// a{} 1  %0A' PARSE"),
    Case(
        "parse.attributes", "'1// a{l=v}{at=x} 1%0A2// a{l=v}{at=y} 2' PARSE"
    ),
    Case(
        "parse.group_boundaries", "'1// a{} 1.5%0A2// b{} 2%0A3// a{} 3' PARSE"
    ),
    Case("parse.string_coercion", "'1// a{} %27x%27%0A2// a{} 3' PARSE"),
    Case(
        "parse.location_elevation",
        "'1/48.0:2.0/100 a{} %27hello%2520world%27%0A=2/10.0:20.0/ T' PARSE",
    ),
    Case("parse.negative_tick", "'-5// a{} 1' PARSE"),
    Case("parse.escaped_name", "'1// %253D{} 1' PARSE"),
    Case("parse.extended_binary", "'1// a{} hex:00ff' PARSE"),
    Case("parse.extended_nested", "'1// a{} [ 1 2 ]' PARSE"),
    Case("parse.empty", "'' PARSE '%0A%0D%0A' PARSE"),
    Case(
        "selection.timeclip_bounds",
        "'10// a{} 1%0A20// a{} 2%0A"
        "30// a{} 3' PARSE 0 GET 30 11 TIMECLIP TICKLIST",
    ),
    Case(
        "selection.timeclip_storage_order",
        "'30// a{} 3%0A10// a{} 1%0A"
        "20// a{} 2' PARSE 0 GET 25 20 TIMECLIP TICKLIST",
    ),
    Case(
        "selection.shrink_first",
        "'30// a{} 3%0A10// a{} 1%0A20// a{} 2' PARSE 0 GET 2 SHRINK TICKLIST",
    ),
    Case(
        "selection.shrink_last",
        "'30// a{} 3%0A10// a{} 1%0A"
        "20// a{} 2' PARSE 0 GET -2 SHRINK TICKLIST",
    ),
    Case("collection.sublist_stride", "[ 0 1 2 3 4 5 6 7 ] 6 0 -2 SUBLIST"),
    Case("collection.sublist_negative", "[ 0 1 2 3 4 5 6 7 ] -2 SUBLIST"),
    Case("collection.flatten", "[ 1 [ 2 [ 3 ] ] [ ] NULL ] FLATTEN"),
    Case("collection.map_null_bool", "{ 'z' NULL 'a' true 'n' 1 }"),
)


class Problem(StrEnum):
    """Typed validation reasons without caller-provided data."""

    ORIGIN = "oracle URL must be a numeric loopback HTTP(S) origin"
    TIMEOUT = "timeout must be finite, greater than 0 and at most 30"
    JSON_CONSTANT = "non-standard JSON number"
    JSON_DUPLICATE = "duplicate JSON key"
    JSON_TYPE = "value was not decoded as strict JSON"
    BEARER = "bearer must contain only visible ASCII characters"
    SCRIPT_BOUND = "script exceeds request bound"
    HOST = "oracle URL is missing a host"


class ValidationError(ValueError):
    """A validated boundary rejected input for a typed reason."""

    def __init__(self, problem: Problem) -> None:
        """Retain the reason without interpolating secret input."""
        super().__init__(problem.value)
        self.problem = problem


class Kind(StrEnum):
    """Execution outcomes, kept distinct from comparison verdicts."""

    OK = "ok"
    HTTP_ERROR = "http_error"
    NETWORK_ERROR = "network_error"
    TIMEOUT = "timeout"
    PROCESS_ERROR = "process_error"
    SPAWN_ERROR = "spawn_error"
    INVALID_JSON = "invalid_json"
    OUTPUT_LIMIT = "output_limit"


@dataclass(frozen=True, slots=True)
class Outcome:
    """An execution result with safe evidence and no error-body text."""

    kind: Kind
    stack: object = field(default=None, repr=False)
    stack_json: str | None = field(default=None, repr=False)
    status: int | None = None
    returncode: int | None = None
    error_type: str | None = None
    errno: int | None = None
    body_sha256: str | None = None
    body_bytes: int = 0
    diagnostic_sha256: str | None = None
    body_truncated: bool = False

    def report(self) -> dict[str, object]:
        """Return safe, JSON-serializable evidence."""
        return {
            "kind": self.kind.value,
            "stack_json": self.stack_json,
            "http_status": self.status,
            "returncode": self.returncode,
            "error_type": self.error_type,
            "errno": self.errno,
            "body_sha256": self.body_sha256,
            "body_bytes": self.body_bytes,
            "diagnostic_sha256": self.diagnostic_sha256,
            "body_truncated": self.body_truncated,
        }


def validate_origin(url: str) -> SplitResult:
    """Require a numeric loopback HTTP(S) origin with no credentials."""
    try:
        parsed = urlsplit(url)
        valid = (
            parsed.scheme in {"http", "https"}
            and parsed.hostname is not None
            and ipaddress.ip_address(parsed.hostname).is_loopback
            and parsed.username is None
            and parsed.password is None
            and parsed.path in {"", "/"}
            and not parsed.query
            and not parsed.fragment
            and parsed.port != 0
            and all(char.isprintable() and not char.isspace() for char in url)
            and "?" not in url
            and "#" not in url
        )
    except ValueError as error:
        raise ValidationError(Problem.ORIGIN) from error
    if not valid:
        raise ValidationError(Problem.ORIGIN)
    return parsed


def validate_timeout(timeout: float) -> None:
    """Reject unbounded or excessive timeouts, also under -O."""
    if not math.isfinite(timeout) or not 0 < timeout <= MAX_TIMEOUT:
        raise ValidationError(Problem.TIMEOUT)


def _reject_constant(_value: str) -> object:
    raise ValidationError(Problem.JSON_CONSTANT)


def _unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValidationError(Problem.JSON_DUPLICATE)
        result[key] = value
    return result


def decode_stack(raw: bytes) -> Outcome:
    """Decode strict JSON stacks with exact decimal numbers."""
    evidence = Outcome(
        Kind.OK,
        body_sha256=hashlib.sha256(raw).hexdigest(),
        body_bytes=len(raw),
    )
    if len(raw) > MAX_RESPONSE:
        return replace(evidence, kind=Kind.OUTPUT_LIMIT)
    try:
        text = raw.decode("utf-8")
        decoded: object = json.loads(
            text,
            parse_float=Decimal,
            parse_int=Decimal,
            parse_constant=_reject_constant,
            object_pairs_hook=_unique_object,
        )
    except (ValueError, InvalidOperation, RecursionError) as error:
        return replace(
            evidence, kind=Kind.INVALID_JSON, error_type=type(error).__name__
        )
    if not isinstance(decoded, list):
        return replace(
            evidence, kind=Kind.INVALID_JSON, error_type="StackShapeError"
        )
    try:
        normalize(decoded)
    except RecursionError as error:
        return replace(
            evidence, kind=Kind.INVALID_JSON, error_type=type(error).__name__
        )
    return replace(evidence, stack=decoded, stack_json=text.strip())


def normalize(value: object) -> object:
    """Ignore object order and numeric spelling only.

    JSON cannot encode WarpScript numeric types; TYPEOF/TOSTRING probes
    cover these explicitly. Negative numeric zero is retained. No float
    rounding, tolerance, Unicode folding or array sorting is used.
    """
    if value is None:
        return ("null",)
    if isinstance(value, bool):
        return ("bool", value)
    if isinstance(value, Decimal):
        return ("number", value, value.is_zero() and value.is_signed())
    if isinstance(value, str):
        return ("string", value)
    if isinstance(value, list):
        return ("array", tuple(normalize(item) for item in value))
    if isinstance(value, dict):
        return (
            "object",
            tuple(
                sorted((key, normalize(item)) for key, item in value.items())
            ),
        )
    raise TypeError(Problem.JSON_TYPE)


def compare(oracle: Outcome, target: Outcome) -> str:
    """Only successful executions can match; equal errors fail."""
    if Kind.OK not in {oracle.kind, target.kind}:
        return "both_failed"
    if oracle.kind != Kind.OK:
        return "oracle_failed"
    if target.kind != Kind.OK:
        return "target_failed"
    if normalize(oracle.stack) == normalize(target.stack):
        return "match"
    return "mismatch"


def _interrupt_socket(active: socket.socket) -> None:
    # Best-effort cancellation: a completed response may close it first.
    with contextlib.suppress(OSError):
        active.shutdown(socket.SHUT_RDWR)


def _post_stack(
    connection: http.client.HTTPConnection,
    *,
    body: bytes,
    headers: dict[str, str],
    deadline: float,
) -> Outcome:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return Outcome(Kind.TIMEOUT)
    active = connection.sock
    if active is None:
        return Outcome(Kind.NETWORK_ERROR, error_type="MissingSocket")
    # Socket timeouts permit endless slow-drip responses.
    # Wall-deadline shutdown interrupts header and body reads.
    timer = threading.Timer(remaining, _interrupt_socket, (active,))
    timer.start()
    try:
        connection.request("POST", "/api/v0/exec", body, headers)
        response = connection.getresponse()
        raw = response.read(MAX_RESPONSE + 1)
    finally:
        timer.cancel()
        timer.join()
    if time.monotonic() >= deadline:
        return Outcome(Kind.TIMEOUT, status=response.status)
    if (
        response.status != http.HTTPStatus.OK
        or response.getheader("X-Warp10-Error-Message") is not None
    ):
        return Outcome(
            Kind.HTTP_ERROR,
            status=response.status,
            body_sha256=hashlib.sha256(raw).hexdigest(),
            body_bytes=len(raw),
            body_truncated=len(raw) > MAX_RESPONSE,
        )
    decoded = decode_stack(raw)
    return replace(
        decoded,
        status=response.status,
        body_truncated=len(raw) > MAX_RESPONSE,
    )


class OracleClient:
    """Execute without proxies, redirects, retries or writes."""

    def __init__(self, url: str, timeout: float, token: str = "") -> None:
        """Validate origin, timeout and environment bearer."""
        self.origin = validate_origin(url)
        validate_timeout(timeout)
        if not all(
            char.isascii() and char.isprintable() and not char.isspace()
            for char in token
        ):
            raise ValidationError(Problem.BEARER)
        self.timeout = timeout
        self.token = token

    def execute(self, script: str) -> Outcome:
        """POST a bounded program; return a typed, safe outcome."""
        body = script.encode("utf-8")
        if len(body) > MAX_SCRIPT:
            raise ValidationError(Problem.SCRIPT_BOUND)
        connection_type = (
            http.client.HTTPSConnection
            if self.origin.scheme == "https"
            else http.client.HTTPConnection
        )
        hostname = self.origin.hostname
        if hostname is None:
            raise ValidationError(Problem.HOST)
        connection = connection_type(
            hostname, self.origin.port, timeout=self.timeout
        )
        headers = {"Content-Type": "text/plain; charset=utf-8"}
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        deadline = time.monotonic() + self.timeout
        try:
            connection.connect()
            return _post_stack(
                connection, body=body, headers=headers, deadline=deadline
            )
        except (OSError, http.client.HTTPException) as error:
            timed_out = (
                isinstance(error, TimeoutError) or time.monotonic() >= deadline
            )
            return Outcome(
                Kind.TIMEOUT if timed_out else Kind.NETWORK_ERROR,
                error_type=type(error).__name__,
                errno=error.errno if isinstance(error, OSError) else None,
            )
        finally:
            connection.close()


class EvalClient:
    """Execute programs in isolated, bounded, joined children."""

    def __init__(self, binary: Path, timeout: float) -> None:
        """Select an executable without inheriting host secrets."""
        validate_timeout(timeout)
        self.binary = binary.resolve()
        self.timeout = timeout

    def execute(self, script: str) -> Outcome:
        """Use stdin, reap on timeout, and never expose stderr."""
        body = script.encode("utf-8")
        if len(body) > MAX_SCRIPT:
            raise ValidationError(Problem.SCRIPT_BOUND)
        try:
            # S603: operator-selected binary, fixed argv, no shell.
            # ruff: ignore[subprocess-without-shell-equals-true]
            child = subprocess.Popen(
                [str(self.binary), "eval", "-"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env={"PATH": os.defpath, "LANG": "C.UTF-8", "TZ": "UTC"},
            )
        except OSError as error:
            return Outcome(
                Kind.SPAWN_ERROR,
                error_type=type(error).__name__,
                errno=error.errno,
            )
        with child:
            try:
                stdout, stderr = child.communicate(body, timeout=self.timeout)
            except subprocess.TimeoutExpired:
                child.kill()
                child.communicate()
                return Outcome(
                    Kind.TIMEOUT,
                    returncode=child.returncode,
                    error_type="TimeoutExpired",
                )
            except OSError as error:
                child.kill()
                child.wait()
                return Outcome(
                    Kind.PROCESS_ERROR,
                    returncode=child.returncode,
                    error_type=type(error).__name__,
                    errno=error.errno,
                )
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
        diagnostic = hashlib.sha256(stderr).hexdigest() if stderr else None
        if child.returncode != 0:
            return Outcome(
                Kind.PROCESS_ERROR,
                returncode=child.returncode,
                body_sha256=hashlib.sha256(stdout).hexdigest(),
                body_bytes=len(stdout),
                diagnostic_sha256=diagnostic,
            )
        decoded = decode_stack(stdout)
        return replace(
            decoded,
            returncode=child.returncode,
            diagnostic_sha256=diagnostic,
        )


def arguments(argv: list[str] | None) -> argparse.Namespace:
    """Parse explicit live options or list only case names offline."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--oracle-url", help="explicit loopback HTTP(S) origin"
    )
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--timeout", type=float, default=5.0)
    parser.add_argument(
        "--case", action="append", choices=[c.name for c in CASES]
    )
    parser.add_argument("--list-cases", action="store_true")
    args = parser.parse_args(argv)
    try:
        validate_timeout(args.timeout)
        if not args.list_cases:
            if not args.oracle_url:
                parser.error("live comparisons require --oracle-url")
            validate_origin(args.oracle_url)
    except ValueError as error:
        parser.error(str(error))
    return args


def redact(text: str, token: str) -> str:
    """Remove literal and JSON-escaped bearer values."""
    if not token:
        return text
    return text.replace(token, "[REDACTED]").replace(
        json.dumps(token)[1:-1], "[REDACTED]"
    )


def _redact_json(value: object, token: str) -> object:
    if isinstance(value, str):
        return redact(value, token)
    if isinstance(value, list):
        return [_redact_json(item, token) for item in value]
    if isinstance(value, dict):
        return {key: _redact_json(item, token) for key, item in value.items()}
    return value


def main(argv: list[str] | None = None) -> int:
    """Exit 0 for matches, 1 for differences, 2 for setup errors."""
    args = arguments(argv)
    selected = [
        case for case in CASES if not args.case or case.name in args.case
    ]
    if args.list_cases:
        sys.stdout.write("\n".join(case.name for case in selected) + "\n")
        return 0
    token = os.environ.get(TOKEN_ENV, "")
    try:
        oracle = OracleClient(args.oracle_url, args.timeout, token)
        target = EvalClient(args.binary, args.timeout)
        with target.binary.open("rb") as executable:
            binary_digest = hashlib.file_digest(executable, "sha256")
    except (OSError, ValueError) as error:
        sys.stderr.write(
            f"setup failed: {type(error).__name__}; details withheld\n"
        )
        return 2
    identity = oracle.execute("REV")
    identity_ok = identity.kind == Kind.OK and identity.stack == [VERSION]
    entries: list[dict[str, object]] = []
    if identity_ok:
        for case in selected:
            reference = oracle.execute(case.script)
            actual = target.execute(case.script)
            verdict = compare(reference, actual)
            entries.append(
                {
                    "name": case.name,
                    "script_sha256": hashlib.sha256(
                        case.script.encode()
                    ).hexdigest(),
                    "verdict": verdict,
                    "oracle": reference.report(),
                    "target": actual.report(),
                }
            )
            sys.stderr.write(f"{verdict.upper()}: {case.name}\n")
    matches = sum(entry["verdict"] == "match" for entry in entries)
    report = {
        "expected_oracle_version": VERSION,
        "oracle_url": args.oracle_url,
        "oracle_identity": identity.report(),
        "identity_ok": identity_ok,
        "oracle_auth": "environment bearer" if token else "none",
        "target_binary_sha256": binary_digest.hexdigest(),
        "target_environment": "isolated; no datastore or host configuration",
        "timeout_seconds": args.timeout,
        "cases": entries,
        "matches": matches,
        "differences": len(entries) - matches,
    }
    sys.stdout.write(json.dumps(_redact_json(report, token), indent=2) + "\n")
    if not identity_ok:
        sys.stderr.write(
            "oracle identity failed; no comparison programs ran\n"
        )
        return 2
    return 0 if matches == len(entries) else 1


if __name__ == "__main__":
    raise SystemExit(main())
