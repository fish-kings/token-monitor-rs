# Token Monitor RS

用 Rust + GPUI 重写的 [Token Monitor](https://github.com/Javis603/token-monitor)：在桌面上查看各种 AI 编程工具的
token 用量、费用和剩余额度。

> **English:** An unofficial, native Rust + GPUI rewrite of
> [Token Monitor](https://github.com/Javis603/token-monitor) by
> [Javis603](https://github.com/Javis603). macOS on Apple silicon is the only tested platform.

> [!NOTE]
> 这是非官方的个人重写项目，与原作者没有隶属关系。想要功能完整、支持 Windows 和 Linux 的稳定版本，请使用
> [原版 Token Monitor](https://github.com/Javis603/token-monitor)。

## 致谢

**感谢原作者 [Javis603](https://github.com/Javis603) 和 Token Monitor 的所有贡献者。** 本项目的产品设计、界面、交互、
数据口径、多语言文案和图标都来自原版，没有原版就没有这个项目。如果你喜欢它，请先去给
[原版仓库](https://github.com/Javis603/token-monitor)点一颗 Star。

同时感谢：

- [tokscale](https://github.com/junhoyeo/tokscale)（Junho Yeo）：读取各工具本地用量的扫描器。本项目使用原作者维护的
  [Javis603/tokscale](https://github.com/Javis603/tokscale) 分支。
- [GPUI Kit](https://gpui-kit.com) 和 GPUI：原生界面框架。

## 下载安装

到 [Releases](https://github.com/fish-kings/token-monitor-rs/releases/latest) 下载 `Token-Monitor-RS-<版本>-arm64.dmg`。

**要求**：Apple 芯片的 Mac，macOS 13 或更高。Intel Mac、Windows 和 Linux 暂时没有安装包。

1. 打开 DMG，把 `Token Monitor RS` 拖进“应用程序”。
2. 第一次打开时，macOS 会提示无法验证开发者，因为安装包没有经过苹果公证。先关掉提示，再到“系统设置 → 隐私与安全性”
   底部点“仍要打开”。
3. 应用出现在菜单栏，默认不显示 Dock 图标。

安装前可以核对文件，结果应与 Release 页面上的 SHA-256 一致：

```sh
shasum -a 256 ~/Downloads/Token-Monitor-RS-*.dmg
```

- 安装包已内置 tokscale，不需要另外安装。
- 安装包**不含桌面小组件**：小组件必须用开发者证书签名。需要的话请[自己打包](#打包-macos-应用)，免费的 Apple ID 就可以。
- 第一次读取某些工具的登录信息时，macOS 可能会询问是否允许访问钥匙串。拒绝也能使用，只是看不到对应的额度。
- 应用不会自动更新，新版本请回到 Releases 页面下载。

## 背景

原版基于 Electron，功能丰富、跨平台。本项目想验证的是：同样的产品能不能用 Rust 做成原生应用，在尽量保持界面和数据一致的
前提下，去掉内置的浏览器内核。

所以这里的原则是**忠实复刻**：界面尺寸、动画参数、统计口径都以原版代码为准，有意不同的地方会单独说明。

## 功能

- **用量统计**：按工具、模型、会话、项目和设备查看 token 与费用，支持今天、本月、全部和多种固定区间
- **额度**：显示 Claude、Codex、Copilot、Antigravity、Grok 等服务的剩余额度、重置时间和历史走势
- **Dashboard**：总览、趋势、活跃天际线、订阅支出、IP 检测
- **随处可见**：菜单栏、悬浮球、屏幕边缘停靠栏、刘海面板、桌面小组件
- **多设备同步**：自建 Hub 或 iCloud
- **命令行**：`tm` 提供无界面采集、Hub 服务和终端面板
- **7 种界面语言**：简体中文、繁體中文、English、日本語、한국어、Español、Português (Brasil)

## 现状

| 平台 | 状态 |
|---|---|
| macOS（Apple 芯片） | 可用，开发和测试都在这个平台上进行。需要 macOS 13 或更高，桌面小组件需要 macOS 14 |
| macOS（Intel） | 打包脚本已考虑，未测试 |
| Windows | 有部分代码，还不能运行，见[适配计划](docs/WINDOWS_PORT.md) |
| Linux | 有少量代码，未测试，暂无计划 |

主要功能已移植完成，目前处于试用和修复阶段。已知不足：

- 还没有自动更新，默认也不会提示新版本
- 安装包没有经过苹果公证，首次打开需要到“系统设置 → 隐私与安全性”里放行
- 桌面小组件已能构建和安装，实际显示和刷新还在验证
- 部分毛玻璃和模糊效果受 GPUI 限制，与原版不完全一致

各模块的详细进度见 [docs/PORTING_PLAN.md](docs/PORTING_PLAN.md)。

## 与原版的差异

| | 原版 | 本项目 |
|---|---|---|
| 技术 | Electron + JavaScript / TypeScript | Rust + GPUI，不含浏览器内核 |
| 平台 | macOS、Windows、Linux | 目前只有 macOS |
| 安装后大小¹ | 294 MB | 99 MB |
| 安装包大小¹ | 128 MB | 38 MB |
| 插件系统 | 支持 | 不支持，也不计划移植 |
| 应用内登录 | 支持 | 不支持；读取本机工具已有的登录，或手动粘贴凭据 |
| Cursor | 支持 | 不单独支持，历史用量归入 Grok 显示 |
| Dashboard | 独立窗口 | 主窗口里的一个普通页面 |
| 有子代理的会话 | 打开后是主会话和子代理的分组列表 | 打开后直接是主会话的对话，子代理收在顶部的文件夹里；Dashboard 抽屉里同样是可展开的文件夹 |
| OpenCode 会话详情 | 合计不含思考 token，比列表略少 | 思考 token 计入输出，合计与列表一致 |
| Claude 会话详情 | 分叉会话带来的回复会重复计算；回复取第一条记录的用量，输出可能没写完 | 与列表用同一条规则：重复的回复只算一次，用量取写完后的值；带来的对话照常显示，不计用量 |
| 上下文窗口 | 只显示已用百分比 | Dashboard 的会话抽屉还列出窗口里各类内容的占用和剩余空间（分类为估算值） |
| Claude 上下文占比 | 按模型上限计算 | 与 Claude Code 的状态栏一致，按自动压缩窗口计算；窗口随会话的模型和 Claude Code 的设置而定 |
| 同名会话 | 只显示标题 | Dashboard 的会话列表在标题后加上开始日期，同一天开始的再加时间 |
| 会话的目录和 ID | 列表里不显示 | 会话列表、Dashboard 的会话列表和抽屉显示目录名和会话 ID；点击目录名复制绝对路径，点击 ID 复制在原工具里恢复这个会话的命令 |
| 刘海面板、边缘停靠栏的会话 | 子代理逐个列出 | 只列主会话，用量包含它的子代理 |
| Droid、Grok 等会话的详情 | 找不到对话记录 | 能打开；没有记录每轮用量的标为不可用。Droid 的标题也从会话记录里读 |
| 会话用过多个模型 | 只有 Claude、Codex、Grok 标出最后使用的模型，其他工具显示“N models” | 能读到记录的工具都标出最后使用的模型，写成“模型 +N”；查不到时写用量最多的模型，悬停提示里会注明 |
| macOS 窗口按钮 | 悬停时出现在右上角 | 系统原生红黄绿按钮，始终显示在左上角 |
| Copilot 额度 | 手动添加 token 或环境变量 | 另外可以只读使用 Copilot CLI 的登录 |
| 自动更新 | 支持 | 不支持，需要手动下载 |
| 额外功能 | — | IP 检测页、OpenCode 免费模型列表 |

¹ 2026-12-25 实测的 Apple 芯片版：原版 0.112.0，本项目 0.1.0（含桌面小组件），两者都内置 tokscale。没有做过内存和性能对比。

**数据互不影响**：两个应用使用同一个数据目录，本项目会读取原版的部分设置作为初始值，但自己的数据只写入 `rs-*` 文件，
不会修改原版的文件。

## 隐私

用量统计读取本机上各工具的日志，在本地完成。应用会在以下情况联网：

- 查询你已登录服务的额度和服务状态
- 更新汇率和模型价格
- 使用 IP 检测，或在 Dashboard 总览里显示网络信息时，访问第三方 IP 查询服务
- 你主动启用的多设备同步

## 技术栈

| 部分 | 使用的技术 |
|---|---|
| 语言 | Rust 1.100（edition 2024），版本固定在 `rust-toolchain.toml` |
| 界面 | GPUI 0.3 + GPUI Kit 1.0 |
| macOS 系统集成 | objc2、AppKit |
| 桌面小组件 | Swift、WidgetKit |
| 用量扫描 | tokscale，作为子进程运行 |
| 本地存储 | SQLite（rusqlite）、JSON |
| 凭据存储 | 系统钥匙串（keyring） |
| 网络 | reqwest + rustls；Hub 服务使用 axum |
| 终端面板 | ratatui |

## 目录结构

| 路径 | 内容 |
|---|---|
| `src/` | GPUI 桌面应用 |
| `crates/tm-core` | 数据模型、工具目录、统计与格式化 |
| `crates/tm-collector` | 调用 tokscale、文件监听、历史归档 |
| `crates/tm-limits` | 各服务的额度查询和凭据管理 |
| `crates/tm-sync` | 多设备同步客户端、iCloud 同步 |
| `crates/tm-hub` | 同步 Hub 服务端 |
| `crates/tm-cli` | 命令行程序 `tm` |
| `native/macos` | 桌面小组件（Swift） |
| `scripts/`、`packaging/` | 打包脚本和资源 |

## 构建与运行

需要通过 [rustup](https://rustup.rs) 安装的 Rust，以及 Xcode 或 Xcode 命令行工具。

```sh
cargo run --release                       # 运行
TOKEN_MONITOR_DEMO=1 cargo run --release  # 用演示数据运行
cargo test --workspace                    # 测试
```

直接用 cargo 运行时，如果本机没有 tokscale，应用会自动下载固定版本并核对 SHA-256。查找顺序是：`TOKSCALE_BIN` 环境变量、
应用内置、已安装的原版应用、`PATH`、本地缓存。

### 打包 macOS 应用

```sh
scripts/package-macos.sh
```

会在 `target/package/` 生成内置 tokscale 的 `.app` 和 DMG。

- 有 Xcode 和 Apple Development 证书（免费 Apple ID 即可）时，会签名并包含桌面小组件。
- 没有证书时使用临时签名，不含小组件。也可以用 `--no-widget` 主动去掉。
- 要分享给别人时用 `--public`：个人证书的签名里带有你的 Apple ID 邮箱，这个选项改用临时签名，并去掉程序里的本机路径。

更多说明见 `scripts/package-macos.sh --help` 和 [native/macos/README.md](native/macos/README.md)。

### 界面截图测试

GPUI Kit 的 driver 用离屏渲染截图，不需要屏幕录制权限：

```sh
cargo build --features driver
printf 'click id:period-tab-1\nscreenshot /tmp/month.png\nquit\n' \
  | TOKEN_MONITOR_DEMO=1 GPUI_KIT_DRIVER=stdin ./target/debug/token-monitor
```

## 后续计划

1. **打磨 macOS 版**：完成桌面小组件和开机自启的实测，修复试用中发现的问题
2. **自动更新**：下载并安装新版本
3. **适配 Windows**：先编译运行，再补托盘、快捷键、安装包，最后是悬浮球和边缘停靠栏，详见
   [docs/WINDOWS_PORT.md](docs/WINDOWS_PORT.md)

以上没有确定的时间表。插件系统和应用内登录不在计划内。

## 许可证

[MIT](LICENSE)。本项目衍生自 MIT 许可的 Token Monitor，原版版权归 Javis 所有，其许可证保留在
[assets/UPSTREAM_LICENSE](assets/UPSTREAM_LICENSE)。随应用分发的 tokscale 同样使用 MIT 许可证，见
[packaging/TOKSCALE_LICENSE](packaging/TOKSCALE_LICENSE)。

各 AI 工具的名称和图标归其各自所有者，此处仅用于标识。
