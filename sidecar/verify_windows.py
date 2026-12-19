"""Stage 1 Windows verification helper for pywechat / pyweixin.

Usage (on Windows 10/11 with WeChat 4.1.6+ logged in):
    python sidecar/verify_windows.py
    python sidecar/verify_windows.py --dump-contacts
"""

from __future__ import annotations

import argparse
import json
import sys

from pyweixin_adapter import PyWeixinAdapter
from wechat_bridge import _configure_stdio_utf8


def main() -> int:
    _configure_stdio_utf8()
    parser = argparse.ArgumentParser(description="只读验证 pyweixin 环境与通讯录读取接口")
    parser.add_argument(
        "--dump-contacts",
        action="store_true",
        help="读取好友列表并打印条数及前 3 条脱敏结构（不会发送任何消息）",
    )
    args = parser.parse_args()

    adapter = PyWeixinAdapter()
    env, account = adapter.probe()
    print("=== 环境探测 ===")
    print(json.dumps(env, ensure_ascii=False, indent=2))
    print("\n=== 当前账号状态 ===")
    print(json.dumps(account, ensure_ascii=False, indent=2))

    if args.dump_contacts:
        print("\n=== 通讯录读取（只读） ===")
        try:
            acct, contacts, warnings = adapter.get_contacts()
            print(f"账号: {acct.get('account')} (id={acct.get('account_id')})")
            print(f"总条数: {len(contacts)}")
            if warnings:
                print("告警:", json.dumps(warnings, ensure_ascii=False, indent=2))
            sample = [
                {
                    "kind": c["kind"],
                    "id_present": bool(c["identity_verified"]),
                    "has_remark": bool(c["remark"]),
                    "has_nickname": bool(c["nickname"]),
                    "tag_count": len(c["tags"]),
                }
                for c in contacts[:3]
            ]
            print("前 3 条字段检查:", json.dumps(sample, ensure_ascii=False, indent=2))
        except Exception as exc:
            print(f"读取失败: {exc}", file=sys.stderr)
            return 1

    print(
        "\n提示：完成以下实机核对后，再在 pyweixin_adapter.py 实现并开启 _verify_target_and_draft："
    )
    print("  1. 同名好友定位与区分")
    print("  2. 好友与群聊重名定位与区分")
    print("  3. 输入框已有草稿时跳过且不清空、不拼接")
    print("  4. 窗口切换/最小化/锁屏时的暂停保护")
    print("  5. 仅对明确选定的测试会话执行试发")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
