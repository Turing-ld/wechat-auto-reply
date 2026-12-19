"""Stdio JSON-lines bridge process between the Tauri Rust backend and pyweixin.

Protocol:
- Reads one UTF-8 JSON object per line from stdin.
- Writes one UTF-8 JSON object per line to stdout (flushed immediately).
- Diagnostic logs go strictly to stderr.
- Exits cleanly on `shutdown` command or stdin EOF so no orphaned process stays alive.
- Opens zero network ports and executes zero dynamic code from input JSON.
"""

from __future__ import annotations

import contextlib
import json
import sys
from typing import Any, TextIO

from pyweixin_adapter import PyWeixinAdapter

ALLOWED_SEND_FIELDS = {
    "request_id",
    "cmd",
    "expected_account",
    "expected_account_id",
    "kind",
    "target_id",
    "target_name",
    "message",
    "dry_run",
}


def _configure_stdio_utf8() -> None:
    for stream in (sys.stdin, sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if callable(reconfigure):
            try:
                reconfigure(encoding="utf-8", errors="replace")
            except Exception:
                pass


def handle_request(adapter: PyWeixinAdapter, req: Any) -> tuple[dict[str, Any], bool]:
    """Processes one decoded request object.

    Returns `(response_dict, should_exit)`.
    """
    if not isinstance(req, dict):
        return (
            {
                "request_id": "",
                "type": "error",
                "code": "invalid_request",
                "message": "请求必须是 JSON 对象",
            },
            False,
        )

    request_id = req.get("request_id")
    if not isinstance(request_id, str):
        request_id = ""
    cmd = req.get("cmd")

    if cmd == "shutdown":
        return ({"request_id": request_id, "type": "ack"}, True)

    try:
        if cmd == "probe":
            env, account = adapter.probe()
            return (
                {
                    "request_id": request_id,
                    "type": "probe",
                    "environment": env,
                    "account_status": account,
                },
                False,
            )

        if cmd == "get_account":
            account = adapter.get_account()
            return (
                {
                    "request_id": request_id,
                    "type": "account",
                    "account_status": account,
                },
                False,
            )

        if cmd == "get_contacts":
            account, contacts, warnings = adapter.get_contacts()
            return (
                {
                    "request_id": request_id,
                    "type": "contacts",
                    "account_status": account,
                    "contacts": contacts,
                    "warnings": warnings,
                },
                False,
            )

        if cmd == "send_message":
            unknown_fields = set(req.keys()) - ALLOWED_SEND_FIELDS
            if unknown_fields:
                return (
                    {
                        "request_id": request_id,
                        "type": "error",
                        "code": "forbidden_field",
                        "message": f"包含不允许的字段: {sorted(unknown_fields)}",
                    },
                    False,
                )
            expected_account = req.get("expected_account")
            expected_account_id = req.get("expected_account_id")
            kind = req.get("kind")
            target_id = req.get("target_id")
            target_name = req.get("target_name")
            message = req.get("message")
            raw_dry_run = req.get("dry_run", False)

            if (
                not isinstance(expected_account, str)
                or (expected_account_id is not None and not isinstance(expected_account_id, str))
                or kind not in ("friend", "group")
                or not isinstance(target_id, str)
                or not isinstance(target_name, str)
                or not isinstance(message, str)
                or not isinstance(raw_dry_run, bool)
            ):
                return (
                    {
                        "request_id": request_id,
                        "type": "error",
                        "code": "invalid_params",
                        "message": "send_message 参数类型或枚举值非法",
                    },
                    False,
                )

            result = adapter.send_message(
                expected_account=expected_account,
                expected_account_id=expected_account_id,
                kind=kind,
                target_id=target_id,
                target_name=target_name,
                message=message,
                dry_run=raw_dry_run,
            )
            return (
                {
                    "request_id": request_id,
                    "type": "send_result",
                    "outcome": result["outcome"],
                    "reason": result.get("reason"),
                },
                False,
            )

        return (
            {
                "request_id": request_id,
                "type": "error",
                "code": "unknown_command",
                "message": f"未知命令: {cmd!r}",
            },
            False,
        )
    except Exception as exc:
        return (
            {
                "request_id": request_id,
                "type": "error",
                "code": "adapter_error",
                "message": str(exc),
            },
            False,
        )


def serve(
    adapter: PyWeixinAdapter | None = None,
    stdin: TextIO | None = None,
    stdout: TextIO | None = None,
) -> int:
    in_stream = stdin if stdin is not None else sys.stdin
    out_stream = stdout if stdout is not None else sys.stdout
    active_adapter = adapter if adapter is not None else PyWeixinAdapter()

    for line in in_stream:
        raw = line.strip()
        if not raw:
            continue
        try:
            req = json.loads(raw)
        except json.JSONDecodeError as exc:
            resp = {
                "request_id": "",
                "type": "error",
                "code": "invalid_json",
                "message": f"JSON 解析失败: {exc}",
            }
            out_stream.write(json.dumps(resp, ensure_ascii=False) + "\n")
            out_stream.flush()
            continue

        # Redirect any third-party `print(...)` inside pyweixin/pywinauto to stderr so the
        # JSON-lines stdout channel can never be corrupted by library log output.
        with contextlib.redirect_stdout(sys.stderr):
            resp, should_exit = handle_request(active_adapter, req)
        out_stream.write(json.dumps(resp, ensure_ascii=False) + "\n")
        out_stream.flush()
        if should_exit:
            break

    return 0


def main() -> int:
    _configure_stdio_utf8()
    protocol_out = sys.stdout
    sys.stdout = sys.stderr
    return serve(stdout=protocol_out)


if __name__ == "__main__":
    raise SystemExit(main())
