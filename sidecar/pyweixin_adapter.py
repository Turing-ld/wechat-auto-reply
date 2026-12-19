"""Windows pyweixin adapter for the local stdio bridge.

Safety contract:
- Lazy-imports `pyweixin` on Windows only so protocol tests run on macOS/Linux.
- Never opens network ports or executes dynamic code from inputs.
- Never clears or appends to an existing input draft.
- Returns `paused` ONLY before any send invocation has started.
- Returns `unknown` if anything throws after invoking the send call.
"""

from __future__ import annotations

import importlib.metadata
import inspect
import platform
import sys
from typing import Any

MAX_MESSAGE_CHARS = 1999

INVALID_WX_ID_SENTINELS = {
    "无",
    "未设置",
    "未设定",
    "暂无",
    "-",
    "--",
    "none",
    "null",
    "n/a",
}


def _sanitize_wx_id(raw_id: str) -> str:
    cleaned = raw_id.strip()
    if not cleaned or cleaned.lower() in INVALID_WX_ID_SENTINELS:
        return ""
    return cleaned


def _detect_desktop_locked() -> bool:
    """Returns True when the Windows interactive input desktop cannot be opened (e.g. locked)."""
    if sys.platform != "win32":
        return False
    try:
        import ctypes

        user32 = ctypes.windll.user32
        DESKTOP_SWITCHDESKTOP = 0x0100
        handle = user32.OpenInputDesktop(0, False, DESKTOP_SWITCHDESKTOP)
        if not handle:
            return True
        user32.CloseDesktop(handle)
        return False
    except Exception:
        # Fail closed if desktop state cannot be queried.
        return True


def _detect_package_version(names: tuple[str, ...]) -> str | None:
    for name in names:
        try:
            return importlib.metadata.version(name)
        except importlib.metadata.PackageNotFoundError:
            continue
    return None


def _normalize_tags(raw: Any) -> list[str]:
    if raw is None:
        return []
    if isinstance(raw, list):
        return [str(x).strip() for x in raw if str(x).strip()]
    if isinstance(raw, str):
        parts = raw.replace("，", ",").split(",")
        return [p.strip() for p in parts if p.strip()]
    return [str(raw).strip()] if str(raw).strip() else []


def _extract_field(item: dict[str, Any], keys: tuple[str, ...]) -> str:
    for key in keys:
        val = item.get(key)
        if val is not None:
            text = str(val).strip()
            if text:
                return text
    return ""


class PyWeixinAdapter:
    """Adapter encapsulating `Hello-Mr-Crab/pywechat`'s `pyweixin` module.

    Stage 1 Windows verification MUST confirm exact UI controls for:
    1. Reading the currently logged-in account identifier.
    2. Verifying opened conversation title & type (friend vs group) after locating.
    3. Reading whether the message input box already contains an unsent draft.

    Until those three checks are verified on the target Windows WeChat 4.1.6+ build,
    `send_message` fails closed (`paused`) instead of blindly typing into an unverified window.
    """

    # Flip to True only after verifying `_verify_target_and_draft` on the target Windows machine.
    target_and_draft_check_verified = False
    # Flip to True only after verifying group chat location & sending behavior on Windows.
    group_send_verified = False

    def __init__(self) -> None:
        self._pyweixin_error: str | None = None

    def _import_pyweixin(self) -> Any:
        if sys.platform != "win32":
            raise RuntimeError("pyweixin 仅支持 Windows 10/11 桌面微信")
        try:
            import pyweixin  # type: ignore[import-not-found]

            return pyweixin
        except Exception as exc:
            self._pyweixin_error = str(exc)
            raise RuntimeError(f"无法导入 pyweixin 模块: {exc}") from exc

    def _detect_wechat_version(self) -> str | None:
        if sys.platform != "win32":
            return None
        try:
            import winreg  # type: ignore[import-not-found]

            for subkey in (
                r"SOFTWARE\Tencent\Weixin",
                r"SOFTWARE\Tencent\WeChat",
                r"SOFTWARE\WOW6432Node\Tencent\Weixin",
                r"SOFTWARE\WOW6432Node\Tencent\WeChat",
            ):
                try:
                    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, subkey) as key:
                        val, _ = winreg.QueryValueEx(key, "Version")
                        if val:
                            return str(val)
                except OSError:
                    continue
        except Exception:
            return None
        return None

    def probe(self) -> tuple[dict[str, Any], dict[str, Any]]:
        warnings: list[str] = []
        verified_caps: list[str] = []
        pyweixin_available = False
        pyweixin_version = _detect_package_version(("pywechat127", "pywechat", "pyweixin"))

        if sys.platform != "win32":
            warnings.append("当前为非 Windows 环境，仅支持本地队列与协议调试，无法执行微信自动化")
        else:
            try:
                self._import_pyweixin()
                pyweixin_available = True
                verified_caps.append("pyweixin_import")
            except Exception as exc:
                warnings.append(str(exc))

        if not self.target_and_draft_check_verified:
            warnings.append(
                "尚未在 Windows 实机验证会话复核与草稿检测，正式发送保持保护锁定（请先运行 sidecar/verify_windows.py）"
            )

        env = {
            "platform": sys.platform,
            "mode": "sidecar-pyweixin",
            "pyweixin_available": pyweixin_available,
            "pyweixin_version": pyweixin_version,
            "python_version": platform.python_version(),
            "wechat_version": self._detect_wechat_version(),
            "verified_capabilities": verified_caps,
            "warnings": warnings,
        }
        return env, self.get_account()

    def get_account(self) -> dict[str, Any]:
        if sys.platform != "win32":
            return {
                "logged_in": False,
                "account": None,
                "account_id": None,
                "desktop_locked": False,
                "detail": "非 Windows 平台无法检测桌面微信登录状态",
            }
        if _detect_desktop_locked():
            return {
                "logged_in": False,
                "account": None,
                "account_id": None,
                "desktop_locked": True,
                "detail": "桌面已锁定，请解锁后重试",
            }
        try:
            pyweixin = self._import_pyweixin()
            contacts_cls = getattr(pyweixin, "Contacts", None)
            if contacts_cls is None:
                from pyweixin.WeChatAuto import Contacts as contacts_cls  # type: ignore[import-not-found]

            checker = getattr(contacts_cls, "check_my_info", None)
            if checker is None:
                return {
                    "logged_in": False,
                    "account": None,
                    "account_id": None,
                    "desktop_locked": False,
                    "detail": "当前 pyweixin 版本未找到 Contacts.check_my_info，请在 Windows 实机核对账号读取接口",
                }
            info = self._call_with_supported_kwargs(checker, close_weixin=False, is_maximize=False)
            if not isinstance(info, dict):
                return {
                    "logged_in": False,
                    "account": None,
                    "account_id": None,
                    "desktop_locked": False,
                    "detail": "未能从微信资料页读取账号字典信息",
                }
            account_name = _extract_field(info, ("昵称", "nickname", "name"))
            account_id = _sanitize_wx_id(
                _extract_field(info, ("微信号", "wxid", "wechat_id", "account_id", "id"))
            )
            if not account_name and not account_id:
                return {
                    "logged_in": False,
                    "account": None,
                    "account_id": None,
                    "desktop_locked": False,
                    "detail": "微信资料信息为空，可能未登录或 UI 控件变化",
                }
            return {
                "logged_in": True,
                "account": account_name or account_id,
                "account_id": account_id or None,
                "desktop_locked": False,
                "detail": None,
            }
        except Exception as exc:
            return {
                "logged_in": False,
                "account": None,
                "account_id": None,
                "desktop_locked": False,
                "detail": f"读取微信账号失败: {exc}",
            }

    def get_contacts(self) -> tuple[dict[str, Any], list[dict[str, Any]], list[str]]:
        account = self.get_account()
        if account["desktop_locked"]:
            raise RuntimeError("桌面已锁定，请解锁后重试")
        if not account["logged_in"]:
            raise RuntimeError(account.get("detail") or "微信未登录")

        pyweixin = self._import_pyweixin()
        contacts_cls = getattr(pyweixin, "Contacts", None)
        if contacts_cls is None:
            from pyweixin.WeChatAuto import Contacts as contacts_cls  # type: ignore[import-not-found]

        getter = getattr(contacts_cls, "get_friends_detail", None)
        if getter is None:
            raise RuntimeError("当前 pyweixin 版本未找到 Contacts.get_friends_detail")

        raw = self._call_with_supported_kwargs(
            getter,
            is_maximize=False,
            close_weixin=False,
            is_json=False,
        )
        if not isinstance(raw, list):
            raise RuntimeError("get_friends_detail 返回值不是列表")

        warnings: list[str] = []
        id_counts: dict[str, int] = {}
        parsed_rows: list[dict[str, Any]] = []
        missing_id_count = 0

        for idx, item in enumerate(raw):
            if not isinstance(item, dict):
                continue
            wx_id = _sanitize_wx_id(
                _extract_field(item, ("微信号", "wxid", "wechat_id", "id"))
            )
            remark = _extract_field(item, ("备注", "remark", "备注名"))
            nickname = _extract_field(item, ("昵称", "nickname"))
            tags = _normalize_tags(item.get("标签") or item.get("tags") or item.get("tag"))
            if wx_id:
                id_counts[wx_id] = id_counts.get(wx_id, 0) + 1
            else:
                missing_id_count += 1
            parsed_rows.append(
                {
                    "kind": "friend",
                    "id": wx_id or f"missing-id-{idx + 1}",
                    "identity_verified": bool(wx_id),
                    "remark": remark,
                    "nickname": nickname,
                    "altname": "",
                    "tags": tags,
                }
            )

        # Mark duplicate IDs as unverified so Rust never merges or preserves altnames ambiguously.
        for row in parsed_rows:
            if row["identity_verified"] and id_counts.get(row["id"], 0) > 1:
                row["identity_verified"] = False
                warnings.append(f"通讯录中微信号「{row['id']}」出现多次，已标记为待核对")

        if missing_id_count > 0:
            warnings.append(
                f"有 {missing_id_count} 位联系人缺少唯一微信号字段，未自动关联历史代称，需人工核对"
            )

        return account, parsed_rows, warnings

    def _verify_target_and_draft(
        self, kind: str, target_id: str, target_name: str
    ) -> tuple[str, str | None]:
        """Placeholder for Stage 1 verified UI target & draft inspection.

        Returns `(status, reason)` where status is:
        - `"ok"`: opened conversation matches `(kind, target_id, target_name)` and input box is empty.
        - `"skip"`: existing input draft found, or ambiguous/mismatched conversation.
        - `"pause"`: cannot safely verify target or input box state (fail closed).
        """
        if not self.target_and_draft_check_verified:
            return (
                "pause",
                "尚未在 Windows 实机完成会话复核与草稿检测验证，已保护性暂停；请先执行 sidecar/verify_windows.py",
            )
        return ("pause", "请在 Windows 实机验证后填入具体的会话标题与草稿检测逻辑")

    def send_message(
        self,
        *,
        expected_account: str,
        expected_account_id: str | None,
        kind: str,
        target_id: str,
        target_name: str,
        message: str,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        # Defensive validation on Python side before touching WeChat UI.
        if not message or not message.strip():
            return {"outcome": "skipped", "reason": "消息为空或全空白"}
        if len(message) > MAX_MESSAGE_CHARS:
            return {
                "outcome": "skipped",
                "reason": f"消息长度 {len(message)} 超过 {MAX_MESSAGE_CHARS} 个字符上限",
            }
        if not target_name.strip():
            return {"outcome": "skipped", "reason": "收件人名称为空"}

        if sys.platform != "win32":
            return {
                "outcome": "paused",
                "reason": "当前为非 Windows 平台，无法调用 pyweixin 发送消息",
            }
        if _detect_desktop_locked():
            return {"outcome": "paused", "reason": "桌面已锁定，已暂停发送"}

        current = self.get_account()
        if current["desktop_locked"]:
            return {"outcome": "paused", "reason": "桌面已锁定，已暂停发送"}
        if not current["logged_in"]:
            return {
                "outcome": "paused",
                "reason": current.get("detail") or "微信未登录或无法确认账号",
            }

        cur_id = (current.get("account_id") or "").strip() or None
        exp_id = (expected_account_id or "").strip() or None
        if exp_id and cur_id:
            if exp_id != cur_id:
                return {
                    "outcome": "paused",
                    "reason": f"账号标识变化（期望 {exp_id}，当前 {cur_id}）",
                }
        elif exp_id != cur_id:
            return {
                "outcome": "paused",
                "reason": "账号唯一标识不完整，无法确认是否仍为原账号",
            }
        elif (current.get("account") or "").strip() != expected_account.strip():
            return {
                "outcome": "paused",
                "reason": f"当前账号为「{current.get('account')}」，与锁定账号「{expected_account}」不一致",
            }

        # Verify opened conversation matches target and has no existing draft BEFORE sending.
        check_status, check_reason = self._verify_target_and_draft(kind, target_id, target_name)
        if check_status == "skip":
            return {"outcome": "skipped", "reason": check_reason}
        if check_status != "ok":
            return {"outcome": "paused", "reason": check_reason}

        if dry_run:
            return {"outcome": "skipped", "reason": "只读验证模式（dry_run）：已校验目标且未发送"}

        if kind == "group" and not self.group_send_verified:
            return {
                "outcome": "paused",
                "reason": "群聊发送尚未在 Windows 实机完成定位与发送验证，已保护性暂停",
            }

        # From this line onward, any failure MUST return `unknown` (never `paused` or retry).
        try:
            pyweixin = self._import_pyweixin()
            messages_cls = getattr(pyweixin, "Messages", None)
            if messages_cls is None:
                from pyweixin.WeChatAuto import Messages as messages_cls  # type: ignore[import-not-found]

            sender = getattr(messages_cls, "send_messages_to_friend", None)
            if sender is None:
                return {
                    "outcome": "skipped",
                    "reason": "当前 pyweixin 版本未找到 Messages.send_messages_to_friend",
                }

            self._call_with_supported_kwargs(
                sender,
                friend=target_name,
                messages=[message],
                clear=False,
                close_weixin=False,
                is_maximize=False,
            )
            return {"outcome": "submitted", "reason": None}
        except Exception as exc:
            return {
                "outcome": "unknown",
                "reason": f"调用发送接口后出现异常，结果待前往微信核对：{exc}",
            }

    @staticmethod
    def _call_with_supported_kwargs(fn: Any, **kwargs: Any) -> Any:
        try:
            sig = inspect.signature(fn)
            params = sig.parameters
            accepts_var_kw = any(
                p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values()
            )
            if accepts_var_kw:
                filtered = kwargs
            else:
                filtered = {k: v for k, v in kwargs.items() if k in params}
        except (TypeError, ValueError):
            filtered = kwargs
        return fn(**filtered)
