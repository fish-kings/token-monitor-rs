# Token Monitor → Rust + GPUI Kit 1.0 移植计划

上游：<https://github.com/Javis603/token-monitor>（Electron，MIT）
目标：用 Rust + `gpui-kit = "1"` 复刻桌面应用的行为与外观，并与上游的数据和配置保持兼容。

## 1. 上游规模盘点

| 区域 | 位置 | 行数（约） | 说明 |
|---|---|---:|---|
| Electron 主进程 + 渲染层 | `src/electron/` | 156k | 主窗口、托盘、刘海、边缘停靠、悬浮球、插件宿主、同步、limits UI |
| 渲染层 CSS | `renderer/*.css` | 19k | 玻璃质感主题、动画、各视图 |
| 共享核心 | `src/shared/` | 82k | 采集器（tokscale 驱动）、用量模型、limits、57 个 provider、配置、同步协议 |
| Hub 服务端 | `src/hub/` | 1.2k | Node + SQLite 多设备 Hub |
| Headless agent / CLI | `src/agent/` | 2.7k | `tm` 命令、TUI 面板 |
| Cloudflare Worker | `worker/` | 10.8k | 与 Hub 协议相同的托管版本 |
| macOS 原生 | `native/`、Swift 脚本 | 4.8k | WidgetKit 小组件、时间线刷新 |
| 测试 | `tests/` | 284k | |

关键事实：**token 统计并不在 JS 里完成**。实际的日志解析由一个 Rust 二进制 [`tokscale`](https://github.com/Javis603/tokscale)（fork 版本，固定在 `scripts/vendor/tokscale.json`）完成，JS 只负责驱动它（`--json --window NAME:SINCE:UNTIL --client … --group-by …`）并做归一化、合并和展示。所以 Rust 移植版直接复用这个二进制（后续也可以以 crate 的形式链接 `tokscale-core`）。

## 2. 目标架构

```
token-monitor-rs/
  crates/
    tm-core/        纯数据：用量模型（Period/Session/Device）、tokscale JSON 归一化、
                    客户端目录与品牌表、数字/金额格式化、配置 schema（serde，与上游 JSON 兼容）
    tm-collector/   tokscale 解析定位 + 子进程驱动、扫描窗口、文件监听（notify）、
                    锚点/增量、会话归档（rusqlite）、历史图、WSL、Cursor/Amp 自同步
    tm-limits/      limits 运行时 + 各 provider 额度抓取（reqwest）、凭据（keyring）、历史库
    tm-sync/        Hub 协议（wire 记录、SSE 订阅）、内嵌 Hub（axum + rusqlite）
    tm-app/         GPUI 桌面应用（本仓库根 crate 起步，后续拆出）
    tm-cli/         `tm` 无头 agent + ratatui 面板
  assets/icons/     从上游复制的 SVG（品牌、动作、视图、设备）
  locales/          从上游 i18n.js 抽取的 8 种语言 JSON
```

兼容约定：
- 数据目录沿用上游路径（macOS：`~/Library/Application Support/Token Monitor`），这样配置、归档和 limits 历史都可以直接读取。
- Hub wire 协议逐字段对齐 `docs/API.md`，Rust 客户端能接入现有的 Node Hub 或 Cloudflare Hub，反过来也一样。
- Cloudflare Worker 和网站**不移植**（它们不属于桌面应用，继续用上游的版本）。

## 3. 里程碑

| # | 里程碑 | 主要内容 | 对应上游 |
|---|---|---|---|
| **M1** | 主窗口骨架 + Tools 视图 | gpui-kit 工程、无边框玻璃卡片窗口、标题栏（Σ. 标志、DAY/MONTH/TOTAL 分段控件、窗口按钮）、合计大数字 + 金额、按工具分组的行（品牌图标、数字、费用、品牌色进度条、缓存命中/未命中/输出明细）、底部视图切换 + Tokens/Cost 切换 + 设置按钮、tokscale 驱动、定时刷新、没有 tokscale 时回退到演示数据 | `renderer/index.html`、`app.js`（tools 部分）、`styles.css`、`collector.js`（窗口扫描）、`usage.js`（行归一化） |
| **M2** | 其余主视图 | Models、Sessions（排序/搜索/工具过滤/会话详情）、Projects、Devices、Trends（skyline/热力图/图表）、Home 总览、Status；MONTH 下拉菜单里的固定区间（昨天/本周/近 7 天/近 30 天） | `sessionRows.js`、`projectRows.js`、`usageCharts.js`、`dashboard/`、`home/` |
| M3 | 设置与偏好 | 全部设置分区（通用/外观/采集/limits/同步/窗口/订阅）、主题预设与强调色、字体缩放、配置持久化、8 种语言 i18n、开机自启 | `settings/`、`themePresets.js`、`i18n.js`、`config.js` |
| M4 | 采集器对齐 | 文件监听 + Smart/Live 模式、全量/增量锚点、会话归档（SQLite）、历史图对账、定价目录与自定义价格、WSL、Cursor/Amp 自同步、项目根解析 | `collector.js`、`usage/`、`fileWatcher.js`、`watchPolicy.js`、`history.js` |
| M5 | Limits | limits 运行时与调度、57 个 provider 额度适配、账号槽、凭据存储、额度历史与告警、burn rate | `shared/limits/`、`shared/providers/*`、`electron/limits/` |
| M6 | 多设备同步 | Hub 客户端（上传调度、SSE）、内嵌 Hub、iCloud 同步、设备面板 | `syncConnection.js`、`embeddedHub.js`、`hub/` |
| M7 | 原生界面 | 托盘/菜单栏（文本 + 进度条模板）、悬浮球、边缘停靠、MacBook 刘海面板、置顶/穿透等窗口行为、全局快捷键、macOS 小组件（保留 Swift WidgetKit，由 Rust 写快照）、自动更新 | `tray*.js`、`floatingBubble.mts`、`edgeDock/`、`notch/`、`macWidget/` |
| M8 | 周边功能 | 订阅支出、导出、Discord RPC、诊断面板、服务状态、live token rate | `subscriptions/`、`exporter.js`、`discordRpc.js`、`liveRate/` |
| M9 | CLI / agent | `tm` 无头 agent、`tm hub`、TUI 面板 | `src/agent/` |
| ~~M10~~ | ~~插件系统~~ | **不做（用户决定）。** 上游插件是在 Chromium 里运行的 JS + Node 后端，1:1 兼容需要嵌入 JS 引擎（deno_core）和一套 UI 桥；用户决定不移植插件系统。Home 里保存的 `plugin:*` 模块会被忽略 | `electron/plugins/` |

## 4. 进度

- **M1：已完成。** 主窗口骨架和 Tools 视图都已实现，数据来自真实的 tokscale 扫描。已与上游的 `collector-anchor.json` 核对：除 Claude 外各客户端数字完全一致，Claude 的差值正好等于快照之后新增的用量。
  - 尚未实现：置顶按钮（M7）、数字滚动动画、文件监听（M4，目前是按 `refreshMs` 定时全量扫描）。主题/浅色模式已在 M3 完成。
- **M2：已完成。** Home、Models、Sessions（含会话详情）、Projects、Devices、Trends 六个视图都已移植，真实数据和演示数据（`TOKEN_MONITOR_DEMO=1`）下都用 GPUI Kit driver 截图核对过。
  - 外壳：从 Home 模块打开的视图会显示 “Back to Home” 返回行（上游 `#viewBackRow`，`homeReturnVisible` 逻辑）；视图菜单会遮挡下层点击；`collected_at` 记录最近一次成功采集的时间，Devices 的 “Synced …” 用它计算。
  - 设置：`deviceId`、`showToolIcons`、`homeModuleOrder`、`hiddenHomeModules`、`homeModuleCounts` 已并入 `Settings`（默认值与上游 `homeModulePreferences.js` 一致）。`showToolIcons` 关闭时，Tools/Models/Sessions/Projects/Devices/Home 的行标记都退回为彩色圆点，与上游 `iconKindFor` 一致。
  - **Models**：按 token 排行、厂商图标与颜色、未归属余量行、按工具展开明细。排行指标已在 M3 的主画面设置中持久化。尚未实现：模型名的 NFC 规范化。
  - **Projects**：项目行、按工具/模型的渐变进度条和占比展开、底部切换。Tools/Models 明细模式已在 M3 持久化（`projectBreakdownMode`）。尚未实现：标签的 NFC 规范化。
  - **Sessions**：排序（Newest/Tokens）、搜索、工具过滤与小计、分页、会话详情（模型、token 构成、速率、复制 id）。尚未实现：逐条 prompt 的交互详情（需要 transcript 读取器，M4）、reasoning effort / 子代理 / 实时上下文仪表（M4）、归档会话（M4，依赖 SQLite 归档）。
  - **Trends**：日/月柱状图、悬停提示、活跃天数/连续天数/活跃时长/峰值卡片，历史来自 `tokscale graph`。尚未实现：点击图表打开 Dashboard（Dashboard 窗口不在当前范围内）、柱子入场动画。
  - **Devices**：本机记录（系统图标、“you” 标记、按工具/模型展开、系统版本、Synced 时间）。尚未实现：多设备（需要同步，M6）。
  - **Home**：Tools/Models/Sessions/Devices 模块，按保存的顺序/隐藏/数量渲染，点击模块进入对应视图。尚未实现：Limits 模块（M5）、Subscriptions 模块（M8）、Trends 热力图模块（随 Dashboard）、会话的 waiting/ended 状态（M4）。
  - 计划内但顺延：Status（服务状态）视图移到 M8；MONTH 下拉里的固定区间（昨天/本周/近 7 天/近 30 天）移到 M4（需要窗口扫描与历史对账）。
- **M3：已完成。** 设置面板（通用 / 主画面 / 外观 / 采集四个分区）、主题与外观、7 种界面语言（另有“跟随系统”）的 i18n 都已移植，并用 GPUI Kit driver 在简体中文和日本語下逐个视图与设置面板截图核对过（CJK 文字没有溢出）。
  - **i18n**：`assets/locales/*.json` 由上游 `i18n.js` 生成，`crate::i18n::t` / `t_with` 使用与上游完全相同的 key（`key@<platform>` 变体、`{name}` 占位、西语复数单位都一致）。外壳、所有视图（空状态、明细行、Tokens/模型切换、Home 模块标题与“N 个运行中”、Sessions 搜索/小计/分页、Devices 相对时间与 “Synced …”、Trends 区间与统计卡）和设置面板都已翻译；tm-core 自己格式化的文案通过 `tm_core::l10n` 钩子跟随当前语言。上游本身没有翻译的文字保持英文：DAY/MONTH/TOTAL 分段标签、TOTAL TOKENS、`calls`、`tok/s`、`you` 标记、图表提示里的 `tokens`。数字用 `en-US` 千分位（与上游 `formatNumber` 一致）；切换语言后整个窗口重新渲染，输入框的占位文字同步更新。
  - **外观**：主题预设/自定义配色/主题代码、玻璃不透明度与深度、文字大小（`theme::ts`，总数大字与图标按钮不缩放，与上游一致）、界面/显示字体；“用量显示”卡片的简写总 Token（`#totalTokensCompact`，`tm_core::compact` 移植 `compactTokens.js`，中日韩语言下可选万/億单位）；高级里的实时指示器、工具图标、标题改用图标（关闭时标题显示 “Token Monitor”，放不下时与上游一样收成 Σ）。总数字号按上游 `fitTotalNumber` 自动缩小，避免和简写徽标挤出省略号。
  - **采集 / Tools 偏好**：已追踪工具列表按上游 `orderedClients` 排序，每行有眼睛（`hiddenClients`）、图钉（`pinnedClients`）和拖拽排序（`clientDisplayOrder`，拖动只在置顶块内时仍是置顶调整，否则转为显式顺序并清空置顶，与 `clientDisplayOrderCommit` 一致），以及重置顺序按钮；Tools 视图按 `toolRowsForPeriod` 应用这三项（`tm_core::client_prefs`）。上游 Home 的工具模块不应用这些偏好，这里也一样。
  - **持久化**：上游 `settings.json` 对重写版只读——启动时读它作为基础，再叠加本应用自己的 `rs-settings.json`（同目录、同样的 key 名和格式），保存只写 `rs-settings.json`，并保留其中未知的 key。这样不会影响用户已安装的 Electron 版。
  - 顺延的设置：固定区间标签页（periodTabOrder 等）→ M4；开机自启、窗口行为、托盘、快捷键、“交换设置与刷新按钮” → M7；Limits → M5；同步/Hub → M6；订阅、导出、Discord、诊断、模型定价、紧凑明细数字、live token rate → M8。
  - GPUI 无法照搬的外观项（不渲染控件）：macOS vibrancy / Liquid Glass 与 Windows Acrylic/Mica 等原生玻璃样式及其着色（tint）、背景图片、数字滚动动画、减少动态效果。
- 工具链：GPUI 0.3 依赖 Rust 1.100 才稳定的标准库 API，项目通过 `rust-toolchain.toml` 固定在 1.100，并带上 rustfmt / clippy 组件（`rustfmt.toml` 设定行宽 120）；`cargo clippy --workspace --all-targets --features driver` 无警告。

## 5. 无法“像素级一致”的地方（提前说明）

- **玻璃材质**：上游依靠 Chromium 的 `backdrop-filter` 以及 macOS vibrancy / Windows Mica。GPUI 可以用 `WindowBackgroundAppearance::Blurred` 加半透明填充来近似，但模糊半径和高光无法逐像素一致。
- **字体**：上游界面字体是 `ui-monospace`（macOS 上就是 SF Mono）。SF Mono 没有公开的字体族名，目前用 Menlo 代替，两者字形略有差别。
- **动画**：弹簧动画和数字滚动效果用 GPUI 的 `Animation` 重新实现，曲线参数沿用上游常量。
- **插件 UI**：不移植（见 M10，用户决定不做）。

## 6. 每个里程碑的验收方式

1. 与上游截图（`.github/assets/showcase/*.png`）并排对比。
2. 对同一份 tokscale JSON fixture，`tm-core` 的归一化结果要与上游 `usage.js` 一致（从上游 `tests/` 移植黄金测试）。
3. 能读取上游已有的配置和数据文件，不报错也不丢字段。
