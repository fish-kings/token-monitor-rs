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

> **Dashboard 不弹窗（用户决定，2026-12-22）**：只有 Dashboard 改为主窗口里的一个普通视图（和其他视图展示方式一致，不弹窗、不切换成放大的独立界面）。其他独立窗口（托盘菜单、悬浮球、边缘停靠、刘海面板、macOS 小组件、Limits 历史卡片等）一律按上游原样复刻。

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
| M7.5 | 打包（自用，用户决定；**放到最后做**，在 M11 之后） | 一条命令：release 编译 → `.app` bundle（Info.plist、图标、资源）→ 嵌入 macOS 小组件扩展（Xcode + 用户自己的免费 Apple ID 个人团队签名，App Group 用 rs 专用 ID）→ 签名（主程序临时签名或同一个人团队）→ 用 `hdiutil` 生成 DMG（拖入“应用程序”的布局）。不做公证、不需要付费开发者账号。自动更新：检查本项目 GitHub Release，下载 DMG 后替换安装（去掉下载隔离标记） | `scripts/`、`native/macos/`、`electron-builder` 配置（参考） |
| M8 | Dashboard + 周边功能 | **Dashboard（作为主窗口里的一个普通视图显示，和 Tools/Models 等视图的展示方式一致：不弹窗、不把主窗口放大成另一种界面——用户决定；其他窗口照上游）**（总览、3D 活跃天际线（上游本身是 Canvas 2D + 自写 yaw/pitch 投影，用 GPUI canvas 路径按同样算法移植，不需要 wgpu）、趋势图表、订阅页/抽屉、拓扑连线动画；Trends 点击打开 Dashboard；Home 的 Trends 热力图模块）、订阅支出（Subscriptions 视图与 Home 模块）、服务状态（Status 视图）、导出、Discord RPC、诊断面板、live token rate | `renderer/dashboard/`、`dashboardUsage.js`、`settings/dashboard.mts`、`subscriptions/`、`exporter.js`、`discordRpc.js`、`liveRate/` |
| M9 | CLI / agent | `tm` 无头 agent、`tm hub`、TUI 面板 | `src/agent/` |
| M11 | 设置补全（最后做，用户决定） | 设置面板逐项对齐上游：主画面两栏布局与各视图细项（Home 模块的额度显示模式/低额度提示/多账号提供商名称/账号数/主页额度提供者、各视图显示数量等）、Limits 各 provider 账号设置（多账号、来源、配置档、Cookie、显示来源、邮箱遮罩、用量项）、外观/工具/显示/同步剩余项、常规里尚未归属 M7/M8 的项。**验收：设置键覆盖率**——上游 renderer 用到的每个 `settings.*` 键，要么已实现，要么列入“顺延/不做”清单（2026-12-22 统计：上游约 1940 个，重写版 275 个） | `renderer/app.js` 设置部分、`index.html`、`styles.css` |
| ~~M10~~ | ~~插件系统~~ | **不做（用户决定）。** 上游插件是在 Chromium 里运行的 JS + Node 后端，1:1 兼容需要嵌入 JS 引擎（deno_core）和一套 UI 桥；用户决定不移植插件系统。Home 里保存的 `plugin:*` 模块会被忽略 | `electron/plugins/` |

## 4. 进度

- **M1：已完成。** 主窗口骨架和 Tools 视图都已实现，数据来自真实的 tokscale 扫描。已与上游的 `collector-anchor.json` 核对：除 Claude 外各客户端数字完全一致，Claude 的差值正好等于快照之后新增的用量。
  - 尚未实现：置顶按钮（M7）、数字滚动动画。文件监听已在 M4 完成。主题/浅色模式已在 M3 完成。
- **M2：已完成。** Home、Models、Sessions（含会话详情）、Projects、Devices、Trends 六个视图都已移植，真实数据和演示数据（`TOKEN_MONITOR_DEMO=1`）下都用 GPUI Kit driver 截图核对过。
  - 外壳：从 Home 模块打开的视图会显示 “Back to Home” 返回行（上游 `#viewBackRow`，`homeReturnVisible` 逻辑）；视图菜单会遮挡下层点击；`collected_at` 记录最近一次成功采集的时间，Devices 的 “Synced …” 用它计算。
  - 设置：`deviceId`、`showToolIcons`、`homeModuleOrder`、`hiddenHomeModules`、`homeModuleCounts` 已并入 `Settings`（默认值与上游 `homeModulePreferences.js` 一致）。`showToolIcons` 关闭时，Tools/Models/Sessions/Projects/Devices/Home 的行标记都退回为彩色圆点，与上游 `iconKindFor` 一致。
  - **Models**：按 token 排行、厂商图标与颜色、未归属余量行、按工具展开明细。排行指标已在 M3 的主画面设置中持久化。尚未实现：模型名的 NFC 规范化。
  - **Projects**：项目行、按工具/模型的渐变进度条和占比展开、底部切换。Tools/Models 明细模式已在 M3 持久化（`projectBreakdownMode`）。尚未实现：标签的 NFC 规范化。
  - **Sessions**：排序（Newest/Tokens）、搜索、工具过滤与小计、分页、会话详情（模型、token 构成、速率、复制 id）。尚未实现：逐条 prompt 的交互详情（需要 transcript 读取器，M4）、reasoning effort / 子代理 / 实时上下文仪表（M4）。归档会话已在 M4 完成。
  - **Trends**：日/月柱状图、悬停提示、活跃天数/连续天数/活跃时长/峰值卡片，历史来自 `tokscale graph`。尚未实现：点击图表打开 Dashboard（Dashboard 窗口不在当前范围内）、柱子入场动画。
  - **Devices**：本机记录（系统图标、“you” 标记、按工具/模型展开、系统版本、Synced 时间）。尚未实现：多设备（需要同步，M6）。
  - **Home**：Tools/Models/Sessions/Devices 模块，按保存的顺序/隐藏/数量渲染，点击模块进入对应视图。尚未实现：Limits 模块（M5）、Subscriptions 模块（M8）、Trends 热力图模块（随 Dashboard）、会话的 waiting/ended 状态（M4）。
  - 计划内但顺延：Status（服务状态）视图移到 M8；MONTH 下拉里的固定区间（昨天/本周/近 7 天/近 30 天）已在 M4 完成。
- **M3：已完成。** 设置面板（通用 / 主画面 / 外观 / 采集四个分区）、主题与外观、7 种界面语言（另有“跟随系统”）的 i18n 都已移植，并用 GPUI Kit driver 在简体中文和日本語下逐个视图与设置面板截图核对过（CJK 文字没有溢出）。
  - **i18n**：`assets/locales/*.json` 由上游 `i18n.js` 生成，`crate::i18n::t` / `t_with` 使用与上游完全相同的 key（`key@<platform>` 变体、`{name}` 占位、西语复数单位都一致）。外壳、所有视图（空状态、明细行、Tokens/模型切换、Home 模块标题与“N 个运行中”、Sessions 搜索/小计/分页、Devices 相对时间与 “Synced …”、Trends 区间与统计卡）和设置面板都已翻译；tm-core 自己格式化的文案通过 `tm_core::l10n` 钩子跟随当前语言。上游本身没有翻译的文字保持英文：DAY/MONTH/TOTAL 分段标签、TOTAL TOKENS、`calls`、`tok/s`、`you` 标记、图表提示里的 `tokens`。数字用 `en-US` 千分位（与上游 `formatNumber` 一致）；切换语言后整个窗口重新渲染，输入框的占位文字同步更新。
  - **外观**：主题预设/自定义配色/主题代码、玻璃不透明度与深度、文字大小（`theme::ts`，总数大字与图标按钮不缩放，与上游一致）、界面/显示字体；“用量显示”卡片的简写总 Token（`#totalTokensCompact`，`tm_core::compact` 移植 `compactTokens.js`，中日韩语言下可选万/億单位）；高级里的实时指示器、工具图标、标题改用图标（关闭时标题显示 “Token Monitor”，放不下时与上游一样收成 Σ）。总数字号按上游 `fitTotalNumber` 自动缩小，避免和简写徽标挤出省略号。
  - **采集 / Tools 偏好**：已追踪工具列表按上游 `orderedClients` 排序，每行有眼睛（`hiddenClients`）、图钉（`pinnedClients`）和拖拽排序（`clientDisplayOrder`，拖动只在置顶块内时仍是置顶调整，否则转为显式顺序并清空置顶，与 `clientDisplayOrderCommit` 一致），以及重置顺序按钮；Tools 视图按 `toolRowsForPeriod` 应用这三项（`tm_core::client_prefs`）。上游 Home 的工具模块不应用这些偏好，这里也一样。
  - **持久化**：上游 `settings.json` 对重写版只读——启动时读它作为基础，再叠加本应用自己的 `rs-settings.json`（同目录、同样的 key 名和格式），保存只写 `rs-settings.json`，并保留其中未知的 key。这样不会影响用户已安装的 Electron 版。
  - 顺延的设置：固定区间标签页布局（periodTabOrder）→ M4 之后（默认统计范围已在 M4 完成）；开机自启、窗口行为、托盘、快捷键、“交换设置与刷新按钮” → M7；Limits → M5；同步/Hub → M6；订阅、导出、Discord、诊断、模型定价、紧凑明细数字、live token rate → M8。
  - GPUI 无法照搬的外观项（不渲染控件）：macOS vibrancy / Liquid Glass 与 Windows Acrylic/Mica 等原生玻璃样式及其着色（tint）、背景图片、数字滚动动画、减少动态效果。
- **M4：已完成。** 常驻采集器（`tm_collector::runtime`）对齐上游 `collector.js`：文件监听 + Live/Smart/Interval 三种模式、全量/增量锚点（`rs-collector-anchor.json`）、会话归档、项目根、定价权威、Cursor/Amp 自同步、自定义扫描路径、WSL 钩子、历史对账都已接入应用；MONTH 下拉的固定区间（本月/昨天/本周/近 7 天/近 30 天）在每个视图生效。
  - **固定区间**：全量扫描在同一个 `--window` 进程里多报 29 个过去日（`d<YYYY-MM-DD>`，上游 `usage/scanWindows.js`），锚点保存 `nativePastRanges`，增量 tick 用“过去区间 + 新 Today”组合（`composeNativeRanges`，`tm_core::ranges`）；日历或周起始与锚点不符时触发一次全量重扫。周起始按系统区域的 CLDR 规则（`weekStartsOn`）。标题栏 MONTH 位显示当前区间（YDAY/WEEK/7D/30D），选中时再点打开 `#monthPeriodMenu`；所选区间写回 `periodMonthMode`，主画面 → 统计与货币里有“默认统计范围”。Tools/Models/Sessions/Projects/Devices/Home 都按所选区间渲染；Trends 与上游一样保留按月柱状图，活跃时长/峰值卡片描述所选区间。scanner 不支持 `--window`（或区间尚未组合）时退回由 History 推导（`fixedPeriodSnapshot`：总量、工具、模型；Sessions/Projects 显示“此范围不提供会话/项目明细”，加载中/历史关闭/不可用显示对应提示，总数显示 “—”）。
  - **会话归档**：`SessionArchiveHook` 在每次扫描后 capture 到 `rs-session-usage-archive.sqlite`（首次只读地用上游 `session-usage-archive.sqlite` 播种），再把来源已删除的会话回放进 Today/Month/All Time 和各固定区间并标记 `archived`（Sessions 活动行以“已归档”开头）。设置 → 采集 → 数据保留：`sessionUsageArchiveEnabled` 开关、当前保留数量、“清除保留数据”（确认后在后台删除并全量重扫）。
  - **项目根**：`ProjectRootHook` 在发布前把 linked worktree 的会话归到所属仓库（`rs-project-roots.json`）。
  - **定价**：每个 tick 计算 pricing revision（目录 + `custom-pricing.json` + 二进制），变化即丢弃锚点并强制历史对账；`PricingCatalogRefresher` 在后台刷新过期目录，扫描始终 `--offline`。
  - **自同步**：Cursor 在 tick 扫描前按共享节流同步（空闲 5 分钟、源事件 10 秒、Full scan 强制并回填）；Amp 导入在 loop 里独立运行，写入线程后触发全量 + 历史扫描，否则只对 Amp 做 Today tick。Cursor（`state.vscdb`）与 Antigravity 数据目录已加入监听根。
  - **自定义扫描路径**：`customScanPaths` → 扫描器的 `TOKSCALE_EXTRA_DIRS`、锚点指纹和额外监听根；设置 → 采集里支持自定义路径的工具行可展开“来源”分组，添加（系统目录选择器，同时开启追踪）/删除路径，超限提示与上游一致。
  - **WSL**：`WslHook`（仅 Windows 且 `wslScanEnabled` 开启时注册）在全量 tick 串行扫描运行中的发行版并冻结到下一次全量；WSL 有用量时不组合固定区间。设置卡片只在 Windows 上显示。
  - **History**：历史对账移进采集器（Trends 不再自己拉取）：启动、每 6 小时、Full scan、定价变化、Amp 导入、跨日时跑完整 `tokscale graph`，其余按 History 间隔只刷新 Today 桶并合并到基线；结果经 `CollectorEvent::History` 推给 Trends 和区间回退。
  - Full scan 按钮改为 `CollectorHandle::refresh(true)`（不再重启采集器）。
  - 验证：`TM_VERIFY=1 cargo run -p tm-collector --example runtime` 中每个增量 tick 的 Today/Month/All Time 与 4 个固定区间都和随后的全量扫描一致；运行中 `lsof` 只看到 `rs-*` 文件，上游 `collector-anchor.json` / `session-usage-archive.sqlite` / `settings.json` / `project-roots.json` 从不被本应用写入。
  - 顺延：自定义区间标签页布局（`periodTabOrder`）、Antigravity 自同步运行（selfsync 未移植）、Cursor 源事件的追补定时器（目前等下一个 tick 或 5 分钟节流）、健康面板其他分组（来源探测、同步状态、修复）、每日历史归档（`daily-history-calendars.json`）、Codex Dots 本地账本、旧版 `session-usage-archive.json` 迁移；WSL 只在 macOS 上编译过非 Windows 分支，未在 Windows 实测。
- **M5：已完成。** 额度（Limits）全量移植：`tm_core::limits` 数据模型，`tm-limits` 运行时（调度、账号槽、重试、重置/燃烧率计时、按需刷新）、HTTP（代理、Retry-After、逐请求跳转策略 follow/manual/error）、凭据库（钥匙串 `Token Monitor RS` / `rs-credentials.json`）、额度历史（`rs-limits-history.sqlite`，首次只读播种上游历史）。
  - **Provider**：上游全部 37 个有额度功能的 provider（claude、codex、cursor、copilot、gemini、kimi、zai、grok、minimax、alibaba、openrouter、deepseek、volcengine、mimo、opencode、antigravity、workbuddy、thirdparty 等），用上游测试载荷做单元测试（tm-limits 共 332 个测试）；Claude 用真实账号做过一次只读请求核对。
  - **界面**：Limits 视图（按目录/所选顺序、多账号分组、过期变灰、未登录行）、Home 额度模块（rows/text/bars 三种布局）、额度历史卡片窗口（悬停 160ms 打开、点击固定、走势图 + 14 天柱状图）、设置 → AI 工具额度（开关、拖拽排序、搜索、凭据输入只显示“已设置”、刷新间隔）、`showLimitUsed`；演示数据（`TOKEN_MONITOR_DEMO=1`）。
  - **隐私**：只读其他工具的凭据来源，不刷新回写、不登录/登出（MiniMax 不再调用 `mcode` 续期）；加密用 RustCrypto（aes-gcm、sha2、hmac）。
  - 顺延 / 未移植：各 provider 的登录流程（OAuth、设备码、浏览器登录）；Claude 网页 Cookie 通道与 CLI `/usage` 兜底；Codex `app-server` 兜底；opencode Cookie 通道；antigravity 只支持 `agy usage` CLI；保存凭据时的试探探测（没有 probe 标志）；alibaba/volcengine 的账号槽快照钩子；StepFun / Sub2API 续期令牌不持久化；`limitsHistoryOpenMode`、Escape 关闭历史卡片；设置里的显示来源、邮箱遮罩、用量项、账号/来源选择器；MiniMax profiles 设置界面（已声明 `store_path`）；Windows/WSL 凭据查找。
- **M6：已完成。** 多设备同步：
  - **`tm-sync`**（协议/载荷/增量/汇总，无 HTTP 依赖，Hub 与客户端共用）：hubProtocol、syncPayload（含字节预算分级）、hubDelta / uploadDelta、完整 normalizePeriod、aggregateDevices（过期设备 stale）、History 统计与序列化、额度汇总、记录合并、固定区间与项目页、同步内容与标题协商、syncedFixedPeriod；客户端：上传（增量、409/413 恢复、History 省略）、调度（额度更新 1s/3s 静默批处理）、SSE 流（v4 增量、重连）、Hub 版本探测。
  - **`tm-hub`**（内嵌 Hub，axum + rusqlite，`rs-hub.sqlite`）：与上游 Node Hub 线协议兼容，用上游自己的上传器在回环地址上实测过，设备记录与 `/api/stats` 与上游完全一致；SSE、鉴权、增量、删除设备、订阅、同步内容/设置、标题策略、项目页、关闭顺序。
  - **iCloud**：只写 iCloud Drive `Token Monitor/rs-sync-v1/`，上游 `sync-v1/` 只读；墓碑、账本、锁、订阅快照。`TOKEN_MONITOR_ICLOUD_ROOT` 可覆盖容器目录。
  - **界面**：设置 → 多设备同步（本地 / 连接 Hub（多个 Hub 配置）/ 本机托管 Hub / iCloud、密钥只存凭据库、状态与版本比较、设备列表与移除、图标选择、附加同步）；Devices 与 Home 显示远端设备；共享模式下 Limits 使用汇总额度。同步设置只读 `rs-settings.json`，不会沿用上游的 Hub 配置。
  - 顺延 / 未移植：Hub 端固定区间接口（`/api/fixed-ranges`、compact ingest，表现同旧版 Hub）、`clientHealth` 完整校验、OpenCode/Qoder/MiniMax 的 Hub 额度特殊规则、附加同步里的模型别名与自定义定价（重写版尚无这两个功能）、`limitRefreshOutcome`、History 内 per-client/model 键按字母序（上游为插入序）、iCloud 监听改为 2 秒轮询、订阅条目完整校验（随 M8）。Cloudflare Worker Hub 不移植（只作为客户端对接）。
- **M7：已完成。** 原生界面全部按上游原样复刻（独立窗口保持独立）：
  - **托盘/菜单栏**：文本、进度条模板图、自定义组合/实时速率/全部额度图像（`tray_layout`/`tray_compose`），托盘菜单（Codex 当前账号只读显示，不做切换——用户决定），组合编辑器。
  - **窗口行为**：置顶、失焦隐藏、穿透、Dock 图标、位置记忆、全局快捷键、开机自启、单实例锁、Space/锁屏行为、设置代理（含 CLI 子进程代理）、首次启动引导窗口、更新提示条（只检查 GitHub Release，不安装——打包见 M7.5）。
  - **边缘停靠**（三个独立窗口：把手/竖栏/卡片）：几何与意图状态机、组合器、卡片（含额度历史）、尺寸滑块、全屏自动隐藏（私有 API）、触控板反馈。
  - **刘海面板**：几何检测、悬停/展开弹簧、摘要（含自定义组合、窄体文字）、主页/额度/会话/明细页、渐变模糊、手势、数字滚动、波纹、历史。
  - **悬浮球**：主窗口缩成药丸（与上游一致）。**macOS 小组件**：Rust 写 schema v10 快照，Swift 扩展改用 rs Bundle ID/App Group（构建需 Xcode，见 M7.5）。
  - **材质**：`src/native/glass.rs`（Liquid Glass/形状裁切/vibrancy 回退/Windows Mica·Acrylic），修复 GPUI Kit 根视图的不透明底色。
  - **补漏（M1–M7 共 68 项 A 类）**：Limits 视图各 provider 布局/余额/额度点数/单行刷新等；会话元数据（14 个 provider）、子 agent 分组、等待/结束、上下文与缓存、明细；采集器客户端健康、每日归档、模型别名、Qoder 分组、汇率、Codex Dots；provider 运行时（Claude 网页/CLI、Codex app-server、OpenCode 网页、Antigravity LS 等；CLI 兜底默认关闭——用户决定）；Hub 固定区间、按天会话区间、clientHealth 校验、Hub 额度策略。
  - 验证：`cargo fmt` / clippy 0 警告 / 1085 个测试通过；驱动截图与只读 CGWindowList 核对。
  - 未验证 / 顺延：Liquid Glass 需 macOS 26；Windows/Linux 代码只做类型检查（A7.2）；托盘点击在本机被刘海遮挡只有单测；邮箱遮罩等设置项 → M11；TPM 与实时速率 → M8；打包与小组件构建 → M7.5。
- **M8：已完成。**
  - **Dashboard**（主窗口里的普通视图，用户决定；宽度 < 960px 时按上游断点堆叠）：顶栏、设备选择、总览、Live Flow、2D 热力图、额度卡、统计卡、会话/运行中/工作区/设备、归属、拓扑（含回退图、扫光）、Trends（柱/K 线、按工具/模型、每日明细）、抽屉（相关条目、组成员、工作区、设备）、设置弹窗、动画；**3D 活跃天际线**（上游 Canvas 2D 投影移植到 GPUI canvas，拖动旋转/缩放/悬停/点击打开当日抽屉）；Home Trends 热力图模块。
  - **订阅**：数据模型/费用计算、`rs-subscriptions.json`（首次只读导入上游 settings.json）、Hub/iCloud 同步、订阅视图、Home 模块、设置、编辑器（日历弹窗、自定义颜色）、Dashboard 订阅页、Limits 与边缘停靠的套餐悬停卡。
  - **实时速率**（tok/s ↔ TPM、按设备/模型）接入托盘、悬浮球、刘海、边缘停靠、底栏、标题、Dashboard；**Status 视图**（上游 4 种状态页格式）；导出；Discord RPC（仅本机 IPC）；诊断（快照、报告裁剪、日志、面板）。
  - 顺延：Status 排序/隐藏/间隔设置行、背景图导入按钮等设置行 → M11；边缘停靠套餐卡仅单测。
- **M9：已完成。** `crates/tm-cli` 二进制 `tm`：Agent / Hub / Agent + Hub 角色（`rs-cli-config.json`）、setup/settings 交互、采集运行（扫描超时、只读预览回放、找不到 tokscale 时按上游清单下载并校验 SHA-256）、`tm hub`、标题同步、`tm doctor`、更新检查（本项目 Release）、ratatui 仪表盘；应用与 CLI 共用 `rs-collector-lock.sqlite`（与上游一致：CLI 运行时桌面版拒绝采集）。顺延：`tm update` 安装 → M7.5；不读取上游保存的密钥（隐私规则）。
- 验证（M8/M9 收尾）：fmt / clippy 0 警告 / 1210 个测试通过。
- 用户决定（2026-12-24）：M11 不做应用内登录（OAuth/网页/设备码/Cursor 导入），只保留手动粘贴与只读读取本机工具登录。
- **M11：已完成。** 设置面板逐项对齐上游：常规（高级、关于+诊断、更新说明、星标动画）、主画面（两栏布局，Home/Limits/Sessions/Status 检查器、Home 额度提供者、时段标签编辑、键盘排序）、窗口（显示方式页签与各表面卡片、edge/notch/bubble/tray 选项、重置按钮）、外观（背景图、缩放、紧凑单位、实时速率范围、动效、厂商色、字体说明）、采集与同步（工具健康明细、Qoder/Codex Dots、WSL、模型别名、自定义定价写入 rs tokscale 配置、单工具重扫）、AI 工具额度（显示来源、邮箱遮罩、用量项、账号槽面板、MiniMax/OpenCode/第三方/MiMo 面板、状态提示与保存校验、18 个自动检测 provider 的已连接账号行）。
  - 覆盖率（复查后）：设置 i18n 键 77.8%（其余为上游未用、仅无障碍、插件、Cursor、应用内登录、M7.5 等），settings.json 键 97.9%；剩余项在 §11 中逐条列明阻碍。
  - 用户决定：Cursor 并入 Grok（去掉 Cursor 客户端与额度，旧 Cursor CLI 会话只读显示在 Grok 下）；不做应用内登录；Factory/Copilot 保持上游行为。
  - 已知限制：界面缩放只缩放文字（GPUI 无运行时整体缩放）；按下缩小等元素缩放效果；无障碍标签。
  - 验证：fmt / clippy 0 警告 / 1247 个测试通过。
- 工具链：GPUI 0.3 依赖 Rust 1.100 才稳定的标准库 API，项目通过 `rust-toolchain.toml` 固定在 1.100，并带上 rustfmt / clippy 组件（`rustfmt.toml` 设定行宽 120）；`cargo clippy --workspace --all-targets --features driver` 无警告。

## 5. 无法“像素级一致”的地方（提前说明）

- **玻璃材质**：上游依靠 Chromium 的 `backdrop-filter` 以及 macOS vibrancy / Windows Mica。GPUI 可以用 `WindowBackgroundAppearance::Blurred` 加半透明填充来近似，但模糊半径和高光无法逐像素一致。
- **字体**：上游界面字体是 `ui-monospace`（macOS 上就是 SF Mono）。SF Mono 没有公开的字体族名，目前用 Menlo 代替，两者字形略有差别。
- **动画**：弹簧动画和数字滚动效果用 GPUI 的 `Animation` 重新实现，曲线参数沿用上游常量。
- **插件 UI**：不移植（见 M10，用户决定不做）。

### 有意与上游不同：Copilot 读取 Copilot CLI 的登录（用户决定，2026-12-25）

上游只认手动添加的 token 和 `COPILOT_API_TOKEN` / `GITHUB_COPILOT_TOKEN`。重写版在两者都没有时，只读地使用 GitHub Copilot CLI 自己的登录（`crates/tm-limits/src/providers/copilot/cli_login.rs`）：

- **来源**：`$COPILOT_HOME|~/.copilot/config.json` 里的当前用户（`lastLoggedInUser`），token 在 macOS 登录钥匙串的 `copilot-cli` 项（账户名 `<host>:<login>:github`）；CLI 用明文保存时读同一 `config.json`。Windows / Linux 的系统凭据库未接入，只支持明文方式。不读 IDE 的 `apps.json`，也不读 `gh` 的登录。
- **顺序**：已保存账号 / 旧配置档 → 环境变量 → CLI 登录。只要有已保存账号（停用的也算），就不读 CLI 登录，与环境变量规则相同（`environment_when_saved = false`）。
- **授权**：通过 `/usr/bin/security` 读取，macOS 可能弹窗。每次运行最多问一次；被拒绝或未回答时显示“需要钥匙串授权”，只有用户手动刷新或 CLI 重新登录后才会再问。
- **隐私**：token 只在内存里，只发给该用户登录的 GitHub 主机；不写入、不刷新、不删除 CLI 的登录。

### 有意与上游不同：macOS 主窗口使用原生红黄绿按钮（用户决定，2026-12-25）

上游是无边框窗口，右上角自绘“−”“×”，平时隐藏，设置页常显。重写版在 macOS 上改用系统自带的三个按钮（`src/native/traffic_lights.rs`），固定在标题行左侧，每个页面都显示；Windows / Linux 仍是自绘的“−”“×”。

- **行为**：红色等同原来的“×”（按设置隐藏到托盘、隐藏弹窗或关闭窗口，经 `windowShouldClose:`）；黄色最小化；绿色缩放，`windowMaximized` 照常保存与恢复。应用没有菜单，Cmd-W 与之前一样不起作用。
- **不提供原生全屏**：上游没有全屏入口，只保存最大化状态，窗口还有 `WINDOW_LIMITS` 上限，所以窗口设为 `FullScreenNone`，绿色按钮是缩放。
- **各模式**：悬浮球收起时隐藏按钮，展开后恢复；托盘弹窗和“桌面”模式禁用绿色按钮，双击标题行也不缩放。
- **标题行**：标题与时段标签按按钮宽度重新计算；置顶按钮仍在右上角悬停显示，时段标签会让出它的位置，不再被盖住（窗口极窄且标签很多时暂时隐藏，与上游相同）。

### 有意与上游不同：Dashboard 与底栏（用户决定，2026-12-25）

- Dashboard 的“趋势”“订阅”页不显示标题行的时段标签（上游只在“订阅”页隐藏）。
- Dashboard 右上角的设置按钮用滑杆图标，与底栏的齿轮区分（上游都是齿轮）。

### 新增：Dashboard 的“IP 检测”页（用户决定，2026-12-25）

上游没有这个页面。它是 Dashboard 的第四个标签，规则在 `src/ip_check/`（解析、评分、检测流程，不含界面），界面在 `src/dashboard/ip_check.rs`。

- **数据**：`ping0.cc/geo` 给出出口 IP 与中文地址；`ip.net.coffee` 的 lookup 与 radar 给出详情。分级、场景评估和提示文字移植自该站点的脚本。详情只在 IP 或 ASN 变化、超过 10 分钟、上次失败或手动刷新时重新获取。
- **总览卡片**：总览页 TOTAL TOKENS 卡片右上角显示四行表格：IP 地址、归属地（国旗与 `ping0.cc/geo` 的中文原文，各语言相同）、代理地址、代理状态；右侧隔一条细线竖排消息数与活跃时间。表格宽度按内容取，放不下常见的值时改用不带标签的三行（出口 IP、归属地、代理），再放不下则移到数字下方，卡片不会因表格变高。选择只取决于窗口宽度、数字和语言，与检测结果无关。每行的悬停提示和无障碍名称说明该行是什么。它与“IP 检测”页共用同一份状态：同一时间只有一次检测，两处结果始终一致，切换标签不会重复请求。检测失败时保留上次的结果并标记，悬停显示原因；首次就失败时三行样式的第二行显示原因。
- **时机**：只有总览页或该页可见时才检测。总览固定每 30 秒一次，不受该页间隔设置影响，30 秒内返回不重复检测；总览的刷新按钮也会触发一次。该页打开时，若总览刚检测过，只补取缺少或过期的详情（间隔关闭时也是如此）。该页的间隔存于 `rs-settings.json` 的 `rsDashboardIpCheckIntervalMs`（默认 30 秒，0 为关闭：仅首次打开时检测一次，之后手动）。演示模式用 `fixture.json`，不联网。
- **代理状态 / 代理地址**：显示检测请求实际使用的代理，顺序与其他请求相同：应用的 `proxyUrl` → 环境变量 → 系统代理。只显示 `host:port`。只开了 SOCKS 或 PAC 时，本应用的请求不经过它，显示“开启 · 未使用”。每次检测新建连接，切换代理或节点后立即反映。
- **隐私**：总览只请求 `ping0.cc/geo`，从不请求 `ip.net.coffee`；详情只在“IP 检测”页可见时获取。请求只带通用 User-Agent，不跟随重定向，响应大小有上限。

### 新增：额度来源 “OpenCode Free”（用户决定，2026-12-25）

上游没有这个来源。它列出 OpenCode Zen 当前免费的模型，与原有的 OpenCode 额度互不影响，可同时开启；id 为 `opencodefree`，默认关闭，在目录中排在 OpenCode 之后。

- **数据**：`GET https://opencode.ai/zen/v1/models`（公开，不带任何凭据）。规则在 `crates/tm-core/src/limits/free_models.rs`：`cost` 中至少有一个基础价格且所有价格为 0 才算免费，不看 `-free` 后缀；`multipliers` 与 `when` 不是价格；没有价格信息的不算。对话模型在前，再按发布日期从新到旧。空列表或无法识别的响应算失败，不显示“0 个”。
- **刷新**：自动刷新 30 分钟内复用上次的列表，手动刷新总是重新获取；失败时保留上次的列表，超时后标为过期。
- **显示**：额度页每个模型一行（“免费”标签、上下文长度、非对话类型）；主页与 Dashboard 额度卡片只占一行，模型在悬停提示里。它没有额度窗口，因此不进入托盘、刘海、侧边栏、悬浮球、小组件、订阅、提醒与额度历史，也不参与“最低剩余”。
- **同步**：只留在本机，不上传；多设备模式下显示本机自己的列表。
- **旧的顺序设置**：已保存的主页或 Dashboard 顺序里没有它时，排在 OpenCode 之后，其他顺序不变。

### 有意与上游不同：子代理收在主会话的文件夹里（用户决定，2026-12-30）

上游打开有子代理的会话时，先显示主会话和子代理的分组列表。重写版的会话列表和 Dashboard 只显示主会话；打开后直接是主会话的对话，子代理收在顶部可展开的文件夹里（`src/views/sessions.rs`）。点子代理进入它自己的对话，返回时回到主会话。

- **范围**：文件夹也列出用量并在主会话里的 Claude 子代理（`<会话>/subagents/agent-*.jsonl`），上游不显示它们。tokscale 只把 fork 类子代理列为单独的会话，其余的计入主会话。
- **归属来源**：扫描器给出 Codex 和 OMP 的主会话；Claude 从目录结构得到；OpenCode 从数据库的 `parent_id` 得到（用户自己 fork 的会话不算子代理）。OMP 子代理的文件以任务名命名，按文件头里的会话 ID 查找，任务名用作标题。
- **Dashboard 抽屉**：主会话一行，下面是可展开的子代理文件夹；点子代理看它自己的数据，返回时文件夹保持展开。主会话那一行只算它自己的用量，并在里面的子代理已经减掉，所以这一行加上文件夹合计等于顶部总数。会话正在进行时，会话记录可能比列表新，两边会短暂差一点。
- **费用**：Claude 会话的费用按 token 比例分给主会话的各轮对话和并在其中的子代理，会话总费用不变。
- **归档**：主会话与子代理的对应关系随归档保存（`parentSessionId`），原始记录清理后仍能归组。
- **例外**：主会话在所选时段内没有用量时，子代理单独成行。
- **数量**：“N 个子代理”等于单独成行的加上并在主会话里的，与文件夹里列出的一致，并按时段分别计算（`crates/tm-collector/src/session_metadata/subagents.rs`）。这个数量不同步，其他设备的会话只数单独成行的。窗口窄、放不下目录名时，数量缩写成图标加数字。
- **刘海面板、边缘停靠**（用户决定，2026-12-31）：同样只列主会话，用量是包含子代理的合计，子代理在运行时主会话算运行中。上游逐个列出。后台审查和 Grok Bot 与上游一样各自成行。

### 有意与上游不同：OpenCode 详情计入思考 token（用户决定，2026-12-30）

OpenCode 把思考 token 与输出分开记录。扫描器把它计入会话的输出和总量，上游的会话详情不计入，所以详情合计比列表略少。重写版的详情把它计入输出（`crates/tm-collector/src/session_detail.rs` 的 `read_opencode`），每轮、每个交换和整个会话的合计都与列表一致；费用仍用 OpenCode 自己的记录。

### 有意与上游不同：Claude 详情的合计与列表一致（用户决定，2026-12-30）

上游的会话详情只看当前这一个文件，有两处与扫描器不同，重写版改为按扫描器的规则计算（`crates/tm-collector/src/claude_replies.rs`）：

- 同一条回复会写多条记录，前面的记录里输出还没写完。上游取第一条，重写版每一项都取各条记录里的最大值。
- 分叉出来的会话带着原会话的回复，子代理也可能重放启动它的那条回复，文件里没有任何标记，只有回复 ID 和请求 ID 相同。这样的回复只算给路径排在最前面的文件（按目录层级比较，`X/subagents/…` 在 `X.jsonl` 之前），用量取所有副本里的最大值。它在其他会话的详情里照常显示，用量和费用为 0。

为了不读完所有文件，先只读每个文件的第一条回复：两个文件有共同的回复时，其中一个的第一条回复必定也在另一个里。结果只缓存在内存里。上下文窗口构成不受影响，带过来的内容确实占着窗口。

### 有意与上游不同：Droid、Grok 等会话也能打开详情（用户决定，2026-12-31）

上游没有这些会话的详情，打开时提示找不到记录。

- **Droid**：读 `~/.factory/sessions/**/<id>.jsonl`。Droid 只记录整个会话的用量，每一轮的用量标为不可用，不估算。标题在索引文件里没有时，从会话记录的第一行读，上游只读索引。
- **Grok**：除了 Cursor 的聊天记录，也读 Grok 自己的 `sessions/<工作区>/<id>/updates.jsonl` 和 `agent-host`。用量按整轮记录。
- **Antigravity**：没有对话数据库的会话改读扫描器的同步缓存，只有用量，没有对话文字。

### 有意与上游不同：多模型会话的标签统一（用户决定，2026-12-31）

上游只有 Claude、Codex、Grok 有“最后使用的模型”，其他工具用过多个模型时显示“N models”。重写版统一为“模型 +N”：

- **最后使用的模型**：扫描器只给出每个模型的用量，没有时间，所以从各工具自己的记录里读最后一条有用量的回复，不算子代理和压缩摘要（`crates/tm-collector/src/session_metadata/latest_model.rs`）。读到的名称要能对上扫描器给出的模型，对不上就留空。只有一个模型时不用读。
- **查不到时**：源文件已删除的归档会话，以及本项目没有读取代码的工具（Gemini、Qwen、Copilot 等），显示用量最多的模型，提示首行写“用量最多”，不写“最后使用”。
- **提示**：会话视图、主页、Dashboard 的会话列表和抽屉用同一个悬停提示，列出每个模型的用量和占比。拓扑图、刘海面板和边缘停靠栏只显示标签。

### 新增：会话的目录名、ID 和启动命令（用户决定，2026-12-31）

会话视图的列表、Dashboard 的会话列表和抽屉标题显示目录名和会话 ID 的前 8 位。点击目录名复制绝对路径，点击 ID 复制启动命令，都不会打开会话。界面在 `src/views/session_links.rs`，命令在 `crates/tm-core/src/session_resume.rs`。

- **命令**：形如 `cd <目录> && claude --resume <ID>`。Claude 只能在启动时的目录里找到会话，所以知道目录时一律先进入目录。各工具的写法来自本机的 `--help` 或官方文档，查不到依据的不猜。
- **只复制 ID**：没有恢复命令的工具（如 WorkBuddy）、Claude 的子代理、Antigravity 桌面版的会话（`agy` 只能打开它自己的会话），以及无法确定属于 Grok 还是 Cursor 的会话。
- **没有路径**：源文件已删除、只剩归档用量的会话和其他设备同步来的会话，目录名不能点击，命令里也没有 `cd`。
- **位置不够时**：原有文字优先，目录名先截断，ID 放不下就不显示。
- **隐私**：路径只用于本机界面和剪贴板，不写日志，也不参与多设备同步。

### 新增：Dashboard 同名会话的开始日期（用户决定，2026-12-31）

从旧对话接着聊时，Claude Code 会新建会话并复制标题，列表里就有几条同名会话。上游只显示标题，重写版在标题后加上开始日期（`src/dashboard/session_dates.rs`）：

- 当前范围内，同一工具有两条以上标题相同的会话时才显示，标题不重复的会话不变。同一天开始的再加时间。
- 日期取全部时间范围内的首次活动，切换时间范围时不变。新会话带着旧对话的回复，而重复的回复只算给其中一个会话，所以日期可能早于真正接着聊的那天。
- 只用在 Dashboard 的会话列表；会话视图的行本来就有最后使用时间。

### 新增：Dashboard 会话抽屉的上下文窗口构成（用户决定，2026-12-30）

上游只有上下文百分比。重写版在会话抽屉的“TOKEN 构成”之后加一节“上下文窗口”：系统提示词、工具、技能、文件、工具结果、会话内容、剩余空间，各自的 token 数和占窗口的比例。计算在 `crates/tm-collector/src/session_context.rs`，界面在 `src/dashboard/context_window.rs`。

- **口径**：描述会话最后一次请求时的窗口，与所选时段无关；压缩之后只算留下的内容。已用和窗口大小与上下文百分比用同一套代码，来自工具自己的记录。有子代理时显示主会话的窗口，进入子代理后显示它自己的。
- **分类**：工具都不记录分类，所以沿对话逐次请求，用相邻两次请求的真实 token 差额校准，按文本长度分配；总和等于已用，界面标“估算”。“文件”指自动载入的说明文件和 @ 引用的文件，读取工具返回的内容算“工具结果”。“技能”包括技能列表和会话中途加载的技能内容；Codex 用命令读取的技能文件、Claude 里由用户直接输入的内置技能无法可靠识别，分别算在“工具结果”和“会话内容”。
- **误差**：没有记录工具定义时，首次请求里解释不了的部分归“工具”；系统提示词也没有记录时，两者按 12:88 拆分，系统提示词可能偏差 60% 以上。
- **各工具**：Claude、Codex、OpenCode、OMP、WorkBuddy、Antigravity 有分类；Grok、DSH、CatPaw 在有记录时只有已用和剩余空间；其他工具没有可靠的窗口大小，不显示。
- **Antigravity**：分类和总数都取自它自己的记录（`gen_metadata`），不标“估算”。这是它自己的计数，比模型返回的输入 token 多约四成；有些请求只记录了总数，这时不显示分类。
- **OpenCode 的窗口大小**：依次读全局配置目录的 `opencode.jsonc`、`opencode.json` 和模型列表；项目目录里的配置和 `OPENCODE_CONFIG` 等环境变量没有读。
- **没有记录的部分**：OpenCode、OMP、WorkBuddy 没有保存工具定义的原文，“系统提示词”和“工具”先算出两者合计，再按固定比例分开，比其他几项粗略。旧版 OpenCode 也没有记录指令文件和技能列表，它们会算在这两项里。读取代码在 `crates/tm-collector/src/session_context/`。
- **读取**：只读本机会话，在后台线程进行；会话没有变化时不重复读取。

### 有意与上游不同：Claude 的上下文占比按自动压缩窗口计算（用户决定，2026-12-31）

Claude Code 从 2.1.336 起，状态栏的占比是“已用 ÷ 自动压缩窗口”，上游仍按“已用 ÷ 模型上限”。重写版与 Claude Code 一致（`crates/tm-collector/src/claude_window.rs`），会话列表、抽屉和同步给其他设备的窗口大小用同一个值：

- 每个会话按最后一次请求的模型计算。上限 1M 且压缩设为自动的模型是 400K，其他模型是它自己的上限；用 `/autocompact` 或设置文件指定过大小的，按指定的值，不超过模型上限。关闭自动压缩时按模型上限。
- 会话由 2.1.336 之前的版本写成时，按模型上限，与当时的状态栏一致。
- 请求已经超过算出的窗口（例如续接一个很长的会话）时，按模型上限，直到下一次压缩。
- 设置依次读取：托管设置、项目的 `settings.local.json` 和 `settings.json`、用户的 `settings.json`；只取与窗口有关的几个字段，按修改时间缓存在内存里，改了设置后下一次刷新生效。
- 看不到的：`--autocompact` 等启动参数、MDM 和服务器下发的设置、给单个子代理指定的窗口。
- 上游把 Haiku 5.5 当成 200K，重写版按官方文档改为 1M。

## 6. 每个里程碑的验收方式

1. 与上游截图（`.github/assets/showcase/*.png`）并排对比。
2. 对同一份 tokscale JSON fixture，`tm-core` 的归一化结果要与上游 `usage.js` 一致（从上游 `tests/` 移植黄金测试）。
3. 能读取上游已有的配置和数据文件，不报错也不丢字段。
