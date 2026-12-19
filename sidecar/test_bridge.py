from __future__ import annotations

import io
import json
import subprocess
import sys
import unittest
from pathlib import Path

SIDECAR_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SIDECAR_DIR))

import pyweixin_adapter  # noqa: E402
import wechat_bridge  # noqa: E402


class FakeAdapter(pyweixin_adapter.PyWeixinAdapter):
    def __init__(self) -> None:
        super().__init__()
        self.calls: list[dict] = []

    def probe(self):
        return (
            {
                "platform": "fake",
                "mode": "fake",
                "pyweixin_available": True,
                "pyweixin_version": "0.0-test",
                "python_version": "3.11",
                "wechat_version": "4.1.6",
                "verified_capabilities": ["fake"],
                "warnings": [],
            },
            self.get_account(),
        )

    def get_account(self):
        return {
            "logged_in": True,
            "account": "测试账号",
            "account_id": "acct-1",
            "desktop_locked": False,
            "detail": None,
        }

    def send_message(self, **kwargs):
        # Simulate noisy `print(...)` inside pyweixin/pywinauto to verify stdout isolation.
        print("NOISY PYWEIXIN LOG THAT MUST NOT ENTER JSON STDOUT")
        self.calls.append(kwargs)
        return {"outcome": "submitted", "reason": None}


class BridgeProtocolTests(unittest.TestCase):
    def test_probe_send_and_shutdown_roundtrip(self) -> None:
        adapter = FakeAdapter()
        requests = "\n".join(
            [
                json.dumps({"request_id": "1", "cmd": "probe"}),
                json.dumps(
                    {
                        "request_id": "2",
                        "cmd": "send_message",
                        "expected_account": "测试账号",
                        "expected_account_id": "acct-1",
                        "kind": "friend",
                        "target_id": "wx-1",
                        "target_name": "张三",
                        "message": "你好 🎉\n新年快乐",
                        "dry_run": False,
                    },
                    ensure_ascii=False,
                ),
                json.dumps({"request_id": "3", "cmd": "shutdown"}),
                json.dumps({"request_id": "4", "cmd": "probe"}),  # must not run after shutdown
            ]
        ) + "\n"
        out = io.StringIO()
        code = wechat_bridge.serve(adapter=adapter, stdin=io.StringIO(requests), stdout=out)
        self.assertEqual(code, 0)
        lines = [json.loads(line) for line in out.getvalue().strip().splitlines()]
        self.assertEqual(len(lines), 3)
        self.assertEqual(lines[0]["type"], "probe")
        self.assertEqual(lines[1]["outcome"], "submitted")
        self.assertEqual(lines[2]["type"], "ack")
        self.assertEqual(adapter.calls[0]["message"], "你好 🎉\n新年快乐")

    def test_rejects_malformed_json_and_forbidden_fields(self) -> None:
        adapter = FakeAdapter()
        requests = "\n".join(
            [
                "{not valid json",
                json.dumps(
                    {
                        "request_id": "bad",
                        "cmd": "send_message",
                        "expected_account": "测试账号",
                        "kind": "friend",
                        "target_id": "wx-1",
                        "target_name": "张三",
                        "message": "hi",
                        "exec": "whoami",
                    }
                ),
            ]
        ) + "\n"
        out = io.StringIO()
        wechat_bridge.serve(adapter=adapter, stdin=io.StringIO(requests), stdout=out)
        lines = [json.loads(line) for line in out.getvalue().strip().splitlines()]
        self.assertEqual(lines[0]["code"], "invalid_json")
        self.assertEqual(lines[1]["code"], "forbidden_field")
        self.assertEqual(len(adapter.calls), 0)

    def test_real_adapter_guards_message_limit_and_fail_closed(self) -> None:
        adapter = pyweixin_adapter.PyWeixinAdapter()
        res_empty = adapter.send_message(
            expected_account="a",
            expected_account_id="1",
            kind="friend",
            target_id="t1",
            target_name="张三",
            message="   ",
        )
        self.assertEqual(res_empty["outcome"], "skipped")

        res_long = adapter.send_message(
            expected_account="a",
            expected_account_id="1",
            kind="friend",
            target_id="t1",
            target_name="张三",
            message="🎉" * 2000,
        )
        self.assertEqual(res_long["outcome"], "skipped")

        res_ok_len = adapter.send_message(
            expected_account="a",
            expected_account_id="1",
            kind="friend",
            target_id="t1",
            target_name="张三",
            message="🎉" * 1999,
        )
        # Fails closed on non-Windows (and unverified Windows builds) with `paused`, never sends.
        self.assertEqual(res_ok_len["outcome"], "paused")

    def test_rejects_non_bool_dry_run_and_sanitizes_sentinel_wx_ids(self) -> None:
        adapter = FakeAdapter()
        req = json.dumps(
            {
                "request_id": "bad-dry",
                "cmd": "send_message",
                "expected_account": "测试账号",
                "kind": "friend",
                "target_id": "wx-1",
                "target_name": "张三",
                "message": "hi",
                "dry_run": "false",
            }
        ) + "\n"
        out = io.StringIO()
        wechat_bridge.serve(adapter=adapter, stdin=io.StringIO(req), stdout=out)
        resp = json.loads(out.getvalue().strip())
        self.assertEqual(resp["code"], "invalid_params")
        self.assertEqual(len(adapter.calls), 0)

        for sentinel in ("", " ", "无", "未设置", "-", "None", "null"):
            self.assertEqual(pyweixin_adapter._sanitize_wx_id(sentinel), "")
        self.assertEqual(pyweixin_adapter._sanitize_wx_id("  wxid_123  "), "wxid_123")

    def test_subprocess_exits_cleanly_on_stdin_eof(self) -> None:
        proc = subprocess.run(
            [sys.executable, str(SIDECAR_DIR / "wechat_bridge.py")],
            input=json.dumps({"request_id": "eof-1", "cmd": "probe"}) + "\n",
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=5,
            check=True,
        )
        lines = [json.loads(line) for line in proc.stdout.strip().splitlines()]
        self.assertEqual(len(lines), 1)
        self.assertEqual(lines[0]["request_id"], "eof-1")
        self.assertEqual(lines[0]["type"], "probe")


if __name__ == "__main__":
    unittest.main()
