# Windows 适配计划（未开始）

记录于 2026-12-25，基于提交 `229b413`。用户要求先记录，**等用户说开始再做**。

## 结论

可以适配，不需要重写：GPUI 支持 Windows（D3D11），采集、额度、同步、账单等核心 crate 可共用。
要改的主要是与系统打交道的部分。代码里已有不少 Windows 分支，但从未在 Windows 上编译成完整应用，
也没有运行过。

在 Mac 上执行 `cargo check --target x86_64-pc-windows-msvc` 会停在 `ring`（缺 Windows SDK 头文件
`assert.h`），还没检查到本项目自己的代码。

## 要做的事

| 模块 | 现状 | 工作 | 位置 |
|---|---|---|---|
| 系统托盘 | 空壳 | 图标、菜单、点击 | `src/native/tray.rs` |
| 全局快捷键 | 空壳 | 注册与注销 | `src/native/shortcuts.rs` |
| 边缘停靠栏 | 空壳 | 窗口控制、多屏幕、鼠标与全屏检测 | `src/edge_dock/native.rs` |
| 悬浮球 | 空壳 | 拖动、置顶 | `src/floating_bubble/native.rs` |
| 标题栏 | 红绿灯按钮仅 macOS | Windows 样式的最小化、关闭按钮 | `src/native/traffic_lights.rs`、`src/main.rs` |
| 单实例、开机自启、置顶（任务栏）、毛玻璃 | 已写，未测试 | 实机测试并修正 | `src/native/{single_instance,autostart,window_behavior,glass}.rs` |
| 密钥存储 | `keyring` 已启用 `windows-native`，未测试 | 实机测试 | `crates/tm-limits/src/credentials/` |
| 各工具登录与日志路径、WSL | 部分已写，未测试 | 逐个工具核对 | `crates/tm-limits`、`crates/tm-collector` |
| 内置 tokscale | 清单已有 `win32-x64`、`win32-arm64` | 打包时放入；`bundled_beside` 目前只认 `.app` | `crates/tm-collector/src/tokscale.rs` |
| 安装包 | 无 | `.exe` 安装程序、图标、版本信息 | 新增脚本 |
| 刘海面板、桌面小组件 | 仅 macOS（与上游一致） | 不做，隐藏相关设置 | `src/notch`、`src/mac_widget` |

上游参考：`../token-monitor-upstream/src/electron/windows*.js`（毛玻璃、悬浮球拖动、标题栏、前台钩子、
不抢焦点输入、任务栏层级、更新）和 `edgeDock/`。另见 `docs/agents/GAP_AUDIT.md` 的 A7.2。

## 顺序

1. **先跑起来**：GitHub Actions 的 Windows 环境自动编译，修编译错误，确认主窗口、用量、额度正常。
2. **日常可用**：托盘、标题栏、快捷键、开机自启、安装包。
3. **补齐体验**：悬浮球、边缘停靠栏、毛玻璃、自动更新。

第 1 步完成后再评估剩余工作量。

## 需要用户提供（待定）

- Windows 10/11 测试机，最好是 x64；Apple 芯片 Mac 的虚拟机只能装 ARM 版 Windows。
- GitHub 仓库（可私有），用于自动编译。
- 代码签名证书（可选）；没有时别人安装会看到 SmartScreen 警告。
