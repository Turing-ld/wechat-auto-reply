# Windows 微信批量发送工具 · v0.1

基于 [PLAN.md](PLAN.md) 落地的本地桌面应用代码结构。全程本地运行，无数据库、服务器、登录后台或云同步。

## 目录结构

- `crates/core/`：纯 Rust 核心库（`default-features = false` 可供 WASM 前端复用 DTO 与校验逻辑）
  - `models.rs`：联系人、代称、冲突、待核对旧代称、任务快照（与 `PLAN.md` 示例 JSON 直接兼容）
  - `template.rs`：`{altname}` 单次字面替换、禁止回退昵称/备注、全空白拒绝、1999 Unicode 字符上限检查
  - `import.rs`：粘贴备注名（显式标注群聊）与严格 JSON 导入（忽略发送状态/历史文本字段，拒绝未知字段）、仅合并已核实同会话且代称一致项、刷新通讯录仅按账号+唯一 ID 保留代称
  - `protocol.rs`：stdio JSON-lines 子进程请求/响应协议
  - `storage.rs`（`native`）：`contacts.json` 与 `task.json` 分离存储、同目录临时文件 + `sync_all` + 原子替换、损坏或未知版本保留原件并拒绝覆盖
  - `engine.rs`（`native`）：单活动批次锁、确认快照锁定、发送前原子写入 `sending`、超时/重启遗留 `sending` → `unknown` 且不自动重试、账号/锁屏变更暂停、无锁 `begin_run` / `prepare_next_send` / `commit_send_outcome` 步进执行
  - `tests/template_and_import.rs`：阶段 2 验收测试
  - `tests/queue_and_storage.rs`：阶段 3 验收测试（含并发防重、写盘失败即暂停、超时/重启恢复、账号切换隔离）
- `sidecar/`：Windows 本地 Python 子进程（封装 `pywechat` / `pyweixin`），详见 [sidecar/README.md](sidecar/README.md)
  - `wechat_bridge.py`：stdio JSON-lines 服务，无网络端口，`shutdown`/EOF 自动退出
  - `pyweixin_adapter.py`：`pyweixin` 适配层（默认 fail-closed 保护）
  - `verify_windows.py`：Windows 阶段 1 只读验证脚本
  - `build_sidecar.ps1`：PyInstaller 打包脚本（输出至 `src-tauri/binaries/`）
  - `test_bridge.py`：跨平台协议与边界测试
- `src-tauri/`：Tauri 2 桌面后端
  - `src/sidecar.rs`：托管 Python 子进程生命周期、超时强杀转 `unknown`、退出时自动关闭子进程
  - `src/mock_bridge.rs`：仅在 `debug_assertions` 且显式设置 `WECHAT_TOOL_MOCK=1` 时启用（Release 构建不包含）
  - `src/lib.rs`：全部 Tauri 命令与 `batch-updated` 实时事件推送
  - `tauri.conf.json` / `tauri.windows.conf.json` / `capabilities/default.json`
- `ui/`：Leptos 0.8 CSR 单页界面（1 名单 → 2 文案 → 3 确认 → 4 执行 → 5 完成），直接复用 `wechat-tool-core` DTO

## 当前环境验证与待完成项

### 本地可直接运行的检查

```bash
# Rust 核心库（阶段 2 & 3 测试）
cargo test -p wechat-tool-core --offline
cargo check -p wechat-tool-core --no-default-features --offline

# Tauri 后端与真实 Rust ↔ Python stdio 子进程联调测试
WECHAT_TOOL_PYTHON=python3.11 cargo test -p wechat-tool-tauri --lib --offline

# Python stdio 协议与保护逻辑测试
python3.11 -m unittest discover -s sidecar -v
```

### 需要在 Windows / 联网环境继续完成的步骤

1. **安装前端编译依赖（需联网一次）**：
   ```bash
   rustup target add wasm32-unknown-unknown
   cargo install trunk tauri-cli
   ```
   然后验证 `ui/` 编译：
   ```bash
   cd ui && trunk build
   ```
2. **Windows 实机验证（`PLAN.md` 阶段 1）**：
   按 `sidecar/README.md` 运行 `sidecar/verify_windows.py --dump-contacts`，记录实际通过的 Windows / Python / `pywechat` / 微信版本，核实并实现 `pyweixin_adapter.py` 中的 `_verify_target_and_draft`（同名、好友与群重名、已有草稿跳过、窗口切换/锁屏暂停），随后才将 `target_and_draft_check_verified` 改为 `True`。
3. **本地开发联调（模拟模式，不发送真实微信消息）**：
   - macOS/Windows debug：`WECHAT_TOOL_MOCK=1 cargo tauri dev`
4. **Windows 打包（`PLAN.md` 阶段 4）**：
   ```powershell
   pwsh sidecar/build_sidecar.ps1
   cargo tauri build --config src-tauri/tauri.windows.conf.json
   ```

## 风险提示

`pywechat` 属于第三方桌面自动化工具。个人本机运行仍有账号风险，请仅向愿意接收消息的联系人发送，并遵守微信平台规则。
