# 使用与统计说明

[返回 README](../README.md)

## 统计与价格规则

等价金额按模型基础美元单价与订阅 Fast 倍率估算。当前调用统计尚未按账号区分。

会话用量将侧聊（Sidechat）与子代理挂在所属主会话下. 展开主会话可分别查看自身、
侧聊和子代理的 Token、等价金额及逐次调用。主会话合计包含这些子会话。
侧聊通过 Codex 的附属线程标记识别, 普通 fork 仍独立统计. 继承的历史调用不重复计费;
关系与已采集用量会保存在本地, 源日志清理后仍可查看.

### 周期的等价 credit

额度换算页默认以美元估算同等用量的 API 成本。在「当前周期换算」标题右侧切换到「credit」，可在当前周期、历史周期和读数明细中查看已用和每 1% 的加权估算。「整窗（公开费率）」估算按该周期观测到的模型组合，用完额度能覆盖多少公开费率 credit。「整窗（加权）」把这些用量折成 GPT-6.2 Sol 等价 credit，便于比较模型组合不同的周期。展开「等价 credit 与模型权重」可查看本账号的拟合结果。购买 credit 的实付金额以订单为准。

每次调用先按模型的公开 credit 单价分别计算未缓存输入、缓存输入和输出，再应用购买 credits 的速度倍率。输出已含推理 token。credit 没有单独的缓存写入费。缺少费率或无法识别速度档的调用单列。费率来源为 [OpenAI 的 Codex 费率表](https://learn.chatgpt.com/docs/pricing#token-rates)。

程序在后台从同一份官方定价文档更新 credit 单价和 [Fast 倍率](https://learn.chatgpt.com/docs/pricing#speed-multipliers)。换算时直接读取本地缓存。新模型已有美元价但缺少 credit 单价时，程序会在 15 分钟冷却期后重试。也可以在「设置」中点击「刷新价格」立即更新。下载或解析失败时保留上次有效数据，离线时可使用内置费率。

官方发布新模型费率后，程序会用统计库中保留的调用补算历史 credit，并重新拟合权重。额度换算使用购买 credits 对应的 Fast 倍率，手动修改美元单价不影响 credit。已保存的美元读数保持不变。

以 GPT-6.2 Sol 的一个公开 credit 为 1 个等价 credit。按账号、套餐和额度窗口分别拟合模型消耗额度的相对速度。每次拟合最多回看两个窗口长度和约 200 个已用百分点，以不重叠的读数区间对齐同期调用。拟合允许各周期有自己的基础扣额速度，主要从同一周期内模型搭配的变化识别权重。跨代模型可通过共同出现、已有权重的模型折算到同一基准。样本太少或模型总以相同比例混用时，缺乏独立估计的模型暂按公开费率计入，界面会标明。

两项整窗估算使用相同的观测区间。例如，首条读数为 20%、最后为 60%，这段调用的公开 credit 和加权 credit 分别除以 40，再乘 100 得到各自的整窗估算。加权口径下，每 1% 的估算乘以 60 就是已用估算。已用额度没有增加时，整窗显示为未知。提前重置、用量百分比下降和已知账号切换都会隔开观测区间。

历史美元保留当时的快照。历史 credits 按最新拟合权重展示。新读数保存各模型的公开 credit 小计，升级前的读数从统计库已保存的调用重建。拟合按各区间有 credit 费率的调用占比降低缺价样本的影响。模型权重和整窗估算都会受整数百分比、未定价调用和本地日志覆盖范围影响。

### Fast 档位与倍率

用量报表采用 [OpenAI 订阅额度倍率](https://learn.chatgpt.com/docs/pricing#speed-multipliers)。
Fast 加价等于按订阅倍率换算后的金额减去 Standard 基础价，已计入等价金额。
Fast 档位同时读取会话 JSONL 的 `thread_settings_applied` 设置与 `logs_2.sqlite` 请求 trace.
逐轮请求的明确档位优先于会话设置, 会话设置优先于 trace 缺失推断; 两种来源分别保存,
trace 不存在、暂时不可读或已被清理时仍使用已保存证据. 设置按轮次生效并随增量扫描保存;
即使设置事件晚于 `task_started`, 首条有效用量出现前仍会更新当前轮次的档位.
子会话不会继承复制的父会话设置. 升级后自动重解析可用日志并修复旧 trace ID 的引号,
保留已采集用量和价格快照.
历史用量也按已公布的订阅 Fast 倍率计算。快照估算使用当时保存的基础 Token 单价，
当前价格重算使用当前有效的基础单价。

### 自动定价与价格快照

新 OpenAI 模型的 Standard 单价从 models.dev 的 OpenAI 目录自动读取. 扫描后检查价格,
后台每 15 分钟检查一次; 有效目录缓存 24 小时, 未知模型或刷新失败按 15 分钟冷却重试.
缺少订阅 Fast 倍率时，符合条件的调用用 Standard 基价暂估，并用黄色标记。
无法估价的调用保留 Token 和未知标记。
新模型的旧快照缺价时使用首次取得的价格回填并标为估算, 后续涨价不改变该回填金额.
手工覆盖保留明确的未知或数字倍率; 账号额度外推只使用已确认的价格.

### 账号额度采样

服务启动后自动读取账号额度, 此后每 65 秒采样一次; 关闭浏览器页面后仍继续记录, 页面打开时也会自动更新.
提前重置需要两次间隔至少 60 秒的读数确认。第一次读数为 0% 时，两次预计重置时间最多相差 30 秒，以排除随读取时间滚动的计时。确认后会记录在“重置日期”中，重置时刻仍标为推算。
“重置日期”页每次展示四个窗口的剩余额度，周额度每页 28 天，点“更早”可翻到最早的本地额度快照。每页分成 64 个时段，每根柱子取该时段最后一次有效读数，空白表示没有采样。
虚线标在重置后读数对应的柱子前。相邻重置合并显示次数，点开后可选择精确时间。选择两个时刻即可查看区间用量。如果连续快照中剩余比例上升且预计到期时刻不变，图下会单独列出这次回升。
正常到期后，如果连续快照显示已用比例保持 0%、预计到期时间随采样滚动且重置卡数量没有变化，首次使用推算出的起点不会重复显示为一次重置。原始快照和历史记录保留。
自动识别需要本地服务持续运行、Codex 已登录且额度查询成功; 服务停止期间未采集的历史无法完整还原.

## 托盘与后台运行

在仓库根目录编译并运行。以下命令适用于 Windows 和 macOS，在 Windows 上也可以写出 `.exe` 后缀。

```sh
cargo build --manifest-path backend/Cargo.toml --release --locked --features desktop
./backend/target/release/codex-token-report --tray
```

默认打开 `http://127.0.0.1:8765`. 加上 `--port 18765` 可指定首选端口;
首选端口被占用或禁止绑定时, 从 `20001` 到 `65535` 依次尝试, 浏览器和托盘使用实际绑定成功的地址.
同一数据目录只运行一个服务实例. 重复启动会打开已有实例的网页并退出新进程;
加上 `--no-browser` 时直接退出新进程, 不打开网页. 进程异常退出后锁自动释放.
加上 `--no-browser` 可仅启动服务与托盘, 启动时不打开网页:

```sh
./backend/target/release/codex-token-report --tray --no-browser
```

托盘菜单提供“打开网页”“重启”和“退出”。Windows 双击图标打开网页，右键显示菜单。
macOS 点击菜单栏图标显示菜单，Linux 按桌面环境的原生方式显示菜单。
关闭网页后服务仍继续采集。选择“重启”会等待服务关闭，再启动同一个可执行文件。更新应用时请先退出再编译。
重启会优先使用当前端口，不会自动打开新标签页。如端口已被占用，可选择“打开网页”访问新地址。
选择“退出”会停止服务并等待正在进行的工作结束。
日志保存在应用数据目录的 `tray.log`（自动轮转）.

Windows 可从 PowerShell 隐藏控制台启动。原有的 pythonw 快捷方式在源码目录仍可用。

```powershell
Start-Process -FilePath .\backend\target\release\codex-token-report.exe -ArgumentList '--tray' -WindowStyle Hidden
```

macOS / Linux 若希望关闭终端后继续运行, 可从图形桌面的终端启动:

```sh
nohup ./backend/target/release/codex-token-report --tray --no-browser >/dev/null 2>&1 &
```

Linux 托盘需在图形桌面会话中运行，编译前安装 GTK 3 和 AppIndicator / Ayatana AppIndicator 的开发库。GNOME 可能需要托盘扩展。系统目录选择使用 zenity 或 kdialog，也可以手动填入路径。

```sh
cargo build --manifest-path backend/Cargo.toml --release --locked --features linux-tray
./backend/target/release/codex-token-report --tray
```

无桌面环境时省略构建参数 `--features linux-tray`，启动时改用 `--no-browser`。Rust 托盘和独立窗口还需在各平台做交互验证。

## 日志目录与数据保存

首次启动扫描所选 Codex 目录中的 `sessions`、`archived_sessions` 和 `logs_2.sqlite`.
默认读取环境变量 `CODEX_HOME`, 未设置时使用当前用户主目录下的 `.codex`: Windows
为 `$env:USERPROFILE\.codex`, macOS / Linux 为 `~/.codex`. 通过 `--codex-home` 可以覆盖.

也可在网页“设置”中选择含 `sessions`、`archived_sessions` 或 `logs_2.sqlite` 的 Codex
主目录. 目录必须已存在且可读; 点击“保存并扫描”后立即切换并扫描, 已有统计和历史继续保留.
目录设置随统计数据库持久保存, 后续启动与 `--scan-only` 默认继续使用.
显式 `--codex-home` 优先于保存的设置; 未保存时才读取 `CODEX_HOME` 或默认目录.

统计数据库默认位于 Windows 的 `$env:LOCALAPPDATA\CodexTokenReport\usage.sqlite3`,
macOS / Linux 为 `~/.local/share/codex-token-report/usage.sqlite3`. 可通过 `--data-dir`
或 `CODEX_TOKEN_REPORT_DATA_DIR` 指定持久数据目录; 不要把它放进将被清空的日志目录.

### 历史数据和回退

升级前退出旧服务，避免两套程序同时处理同一个目录。Rust 会用 SQLite 在线备份接口读取旧统计库已提交的内容（含 WAL），对备份运行 `quick_check`，成功后才升级表和索引。可在数据目录的 `backups/before-rust-*.sqlite3` 找到这份快照。已完成该步骤的库和全新库不会在每次启动时重复备份。备份与统计库一样包含私密信息。

Rust 沿用旧检查点、事件标识、价格快照、设置和额度历史。如需回看升级前状态，先退出服务，把同一目录下现有数据库及其 WAL 文件一起保留，再将升级前的备份复制到**新的空数据目录**并命名为 `usage.sqlite3`，用 `--data-dir` 指向它。该备份只包含升级前的数据。

### 长时间范围汇总

用量总览和 CSV 导出共用本地数据库中的小时汇总。快照价和现价分别保存，切换日期范围或重启程序后仍可复用。程序按 UTC 小时保存数据，按设置的时区展示。当前小时和查询边界上未选满的小时会读取原始调用，保留精确的起止时间。

网页服务扫描后，若已有至少 24 个包含记录的历史小时，后台会从最近的小时开始分批补齐。首次升级后立即打开长时间范围，可能仍需等待计算。补录、排除或修正调用只需更新受影响的小时。计价依据或时区改变后会重新建立对应汇总。

### 扫描耗时

扫描跳过未变化的 JSONL, 对追加内容增量读取. 档位按现有证据重新计算, 仅写入分类、
证据来源或计价模型发生变化的记录; 后到的 trace 和覆盖区间仍可修正历史分类.
自动扫描通常只检查监听器报告的日志路径。目录变动、监听恢复或文件读到一半又变化时，
会安排全量补扫。启动、手动和定时扫描也会检查整个目录。自动扫描的 `discovered_files`
表示这次检查的文件数。

已有浏览器标签页通过 `/api/usage-events` 接收扫描完成通知，网络中断时仍会检查 `/api/health`。网页发起手动扫描时传入 `{"background_prices":true}`，本地扫描完成后立即返回，在线价格检查放在后台进行。价格更新后再读取受影响的报表。原来不带请求体的 `POST /api/scan` 仍等待价格检查完成。

`--scan-only`、`POST /api/scan` 的结果及报表中的 `last_scan` 包含 `duration_seconds`
和 `timings_seconds`. 分阶段字段为 `discovery`（文件发现与检查点读取）、`session_files`
（日志读取及入库）、`priority_trace`、`classify_service_tiers`、`price_snapshots` 和
`session_titles`. 耗时使用单调时钟, 包含价格快照和会话标题处理; 不包含等待扫描锁、
保存耗时记录本身、后续在线价格刷新或前端报表刷新. `finished_at` 在这些扫描阶段完成后记录.

## 指定 Codex CLI

实时额度查询需要通过 ChatGPT 登录 Codex。报表会查找 `PATH` 中的 CLI、Windows 桌面版自带的 CLI，以及 macOS 在 `/Applications` 或 `~/Applications` 下安装的 Codex.app。只有一个候选时直接使用，多个候选时优先使用支持重置卡明细的版本。若只读到数量，仍会显示可用次数；读不到数量时显示未知。已知到期时间的卡会在到期前 72 小时内提醒。

如需固定使用某个 CLI，可指定可执行文件：

```sh
export CODEX_TOKEN_REPORT_CODEX_BIN="/path/to/codex"
```

Windows PowerShell 对应设置:

```powershell
$env:CODEX_TOKEN_REPORT_CODEX_BIN = "C:\path\to\codex.exe"
```

## 更多命令

只更新本地统计数据库, 不启动网页:

```powershell
./backend/target/release/codex-token-report --scan-only
```

指定 Codex 目录和数据目录（Windows / PowerShell）:

```powershell
./backend/target/release/codex-token-report `
  --codex-home "$env:USERPROFILE\.codex" `
  --data-dir "$env:LOCALAPPDATA\CodexTokenReport"
```

macOS / Linux 对应命令:

```sh
./backend/target/release/codex-token-report --codex-home "$HOME/.codex" --data-dir "$HOME/.local/share/codex-token-report"
```

## 可选桌面窗口

桌面窗口由 wry 调用系统 WebView。Windows 和 macOS 使用上面的 `--features desktop` 构建。Linux 需要 GTK 和 WebKitGTK 等开发库，构建时使用 `--features linux-tray,desktop`。

```sh
./backend/target/release/codex-token-report --desktop
```

## 前端构建与更新

仓库已包含前端构建产物, 正常启动不需要 Node.js. 如果更新或修改了 `frontend/` 中的前端源码,
需要安装 Node.js 20 或更新版本, 并在仓库根目录重新安装前端依赖、编译前端（Windows / macOS / Linux 均适用）:

```powershell
npm --prefix frontend ci
npm --prefix frontend run build
```

构建产物会更新到 `src/codex_token_report/static/webui/`。关闭旧服务后，在仓库根目录重新编译并启动，然后刷新浏览器页面。Linux 根据上文替换构建选项。

```powershell
cargo build --manifest-path backend/Cargo.toml --locked --release --features desktop
./backend/target/release/codex-token-report
```

后端不会自动重载; 若页面与运行中的后端版本不匹配, 统计区会明确提示重启.

## 开发与测试

Rust 后端的测试使用临时目录。原 Python 实现作为旧版兼容和数据对照基线，相关测试和校验脚本使用 Python 3.12+ 与 uv。

后端内嵌 `backend/api/` 下的接口说明，保留 `/openapi.json`、`/docs`、`/redoc`。后两个文档页面与旧版一样会加载外部样式和脚本，普通报表使用内嵌前端。修改接口或 Cargo 版本后，更新 `scripts/export_openapi.py` 中的接口差异并用 `uv run python scripts/export_openapi.py` 重新导出，再构建后端。

```powershell
cargo test --manifest-path backend/Cargo.toml --locked
cargo clippy --manifest-path backend/Cargo.toml --locked --all-targets -- -D warnings
uv sync --locked --extra dev
uv run --extra dev ruff check src tests scripts
uv run --extra dev pytest
uv run python scripts/verify_rust_backend.py
```

WebUI 使用 React, 源码位于 `frontend/`, 按页面、共享组件、数据请求和翻译模块拆分.
生产构建内嵌于 Rust 程序，正常启动不需要 Node.js。修改前端需安装 Node.js 20 或更新版本。

```powershell
cd frontend
npm ci
npm test
npm run build
```

热更新开发和扩展方式见 [前端开发说明](../frontend/README.md).

## 扫描性能对照

### 目录遍历和文件属性读取

手动、启动和定时扫描会同时遍历子目录、读取文件属性和查询 SQLite 检查点。文件发现和日志解析依次执行，各自最多使用 4 个工作线程。每个 JSONL 文件都按路径查询大小和修改时间，避免漏掉写入句柄尚未关闭的追加记录。文件监听触发的小范围扫描仍只检查收到的路径。

在 Windows 上对比已优化 SQLite 写入的两个 Rust release 版本。两版使用同一份含 163,773 条用量的历史库快照、1,052 个冻结的日志文件和 1 个测试文件，分别启动离线服务。每组先预热两次，再交替发起手动扫描。下表取本机 `POST /api/scan` 请求耗时的中位数，包含 HTTP 往返，不含前端报表刷新。

| 单次扫描 | 串行发现 | 并行发现 | 耗时降低 | 每版计时次数 |
| --- | ---: | ---: | ---: | ---: |
| 文件未变 | 117.8 毫秒 | 59.9 毫秒 | 49% | 36 |
| 追加 1 条用量 | 119.6 毫秒 | 63.9 毫秒 | 47% | 36 |
| 追加 500 条用量 | 304.2 毫秒 | 239.3 毫秒 | 21% | 12 |
| 追加 2,000 条用量 | 638.9 毫秒 | 548.1 毫秒 | 14% | 6 |

追加 1 条时，发现文件阶段（`discovery`）从 94.9 毫秒降至 39.2 毫秒，整个请求的第 90 百分位耗时从 131.8 毫秒降至 75.6 毫秒。对照结束后，两份统计库的 10 张业务表和 44 个索引一致，均通过 SQLite 完整性和外键检查。各轮测试的日志快照、历史库和机器负载有差异，表内配对数据可直接比较。

另一次复测直接读取本机 1,052 个日志文件所在的目录、trace 库和会话标题，仍使用两个隔离的统计库副本。预热后交替执行 30 组扫描，排除其中 6 组有变化的样本。剩余 24 组无变化扫描的 HTTP 中位耗时从 122.6 毫秒降至 69.7 毫秒，其中发现文件从 93.4 毫秒降至 41.0 毫秒。

复测时将 SQLite 优化版和目录遍历优化版分别编译到以下两个目录，或替换程序路径。脚本会临时复制私密日志和两份统计库到 `.data/`，正常结束后自动清理。

```powershell
$builds = @("--baseline-binary", "backend\target\sqlite-write\release\codex-token-report.exe", "--binary", "backend\target\discovery\release\codex-token-report.exe")
uv run python scripts/benchmark_scan.py --codex-home "$HOME\.codex" @builds --append-history "$env:LOCALAPPDATA\CodexTokenReport\usage.sqlite3"
```

### SQLite 写入优化

两个 Windows Rust release 版本都使用最多 4 个解析线程，按文件顺序写入 SQLite。对照版本为 `64c64ad`。扫描导入期间，SQLite 在内存中保存语句回滚所需的临时数据。空库首次处理至少 128 个文件时，先写入首批数据，再在同一事务内建好 12 个查询索引。已有记录的库保留索引，WAL、同步策略和外键检查保持不变。

| 场景 | 优化前 | 优化后 | 计时次数 |
| --- | ---: | ---: | ---: |
| 空库首次导入，含进程启动和退出 | 10.23 秒 | 5.37 秒 | 4 |
| 手动扫描，无文件变化 | 104 毫秒 | 105 毫秒 | 12 |
| 同一个文件追加 1 条用量 | 112 毫秒 | 111 毫秒 | 16 |
| 同一个文件追加 500 条用量 | 365 毫秒 | 293 毫秒 | 10 |
| 同一个文件追加 2,000 条用量 | 934 毫秒 | 698 毫秒 | 6 |

每个场景使用相同的离线 JSONL 副本，交替执行两个版本，取各自中位数。未清空系统文件缓存，未复制 trace 库和标题索引。首次导入读取 1,050 个文件，共 2,195,609,589 字节。两版均写入 47,007 条用量，报告 1 个解析错误，10 张表的业务数据和 44 个索引一致。

手动扫描使用同一份含 163,603 条用量的历史库快照，各自启动独立服务。每组先预热两次，再计时本机 `POST /api/scan` 请求，包含目录检查和 HTTP 往返，不含页面渲染。追加 1 条时，优化版检查目录就用了约 86 毫秒。追加 2,000 条时，解析和写入阶段（`session_files`）从 622 毫秒降至 374 毫秒。

复测时将两个版本分别编译至不同目录，替换以下示例中的程序路径。脚本在 `.data/` 中临时保存私密日志，第二条命令还会生成两份统计库副本，正常结束后自动清理。

```powershell
$builds = @("--baseline-binary", "backend\target\release\codex-token-report.exe", "--binary", "backend\target\sqlite-write\release\codex-token-report.exe")
uv run python scripts/benchmark_scan.py --codex-home "$HOME\.codex" @builds
uv run python scripts/benchmark_scan.py --codex-home "$HOME\.codex" @builds --append-history "$env:LOCALAPPDATA\CodexTokenReport\usage.sqlite3"
```

### 最初的 Python 与 Rust 对照

Windows 本机实测，Python 3.12，Rust release。两套实现依次读取同一批冻结的 JSONL 副本，未清空操作系统文件缓存。测试时关闭了在线价格和账号读取，未复制源目录的 trace 库和标题索引。不同磁盘、后台负载和数据分布下，结果会有差异。

| 场景 | Python | Rust | 加速 |
| --- | ---: | ---: | ---: |
| 空库首次导入，含进程启动和退出 | 101.61 秒 | 11.11 秒 | 9.14 倍 |
| 文件未变，再次执行扫描命令 | 2.34 秒 | 0.29 秒 | 8.13 倍 |
| 历史库每次追加一条记录后手动扫描，取内部耗时中位数 | 833 毫秒 | 108 毫秒 | 7.73 倍 |

前两项使用 1,043 个文件，共 2,185,801,010 字节，Python 先运行，各计时一次。两版导入的 46,664 条用量、46,791 条会话额度观测和 46,664 条价格快照相符，均报告 1 个解析错误。对照脚本在每轮结束后按主键检查 10 张表，解析器状态按 JSON 内容比较，忽略运行时写入时间，浮点数绝对误差上限为 0.000001。

第三项使用 1,044 个文件和已有约 16 万条用量的统计库副本。两个版本交替追加一条模拟记录、扫描整个目录并从同一个检查点续读。各预热一次，再各测 8 次。每轮核对只扫描 1 个变化文件、只追加 1 条用量。计时采用 `duration_seconds`，不含文件监听合并等待、首次升级备份、HTTP 和渲染。

复现时先编译 release，再使用以下命令。它们会把私密数据临时复制到仓库的 `.data/`，正常结束时自动清理。请预留充足磁盘空间。第一条命令以只读方式打开指定库，用副本对比新旧离线接口。后两条分别运行上述导入和追加测试。可用 `--limit 50` 缩小日志样本，或在导入测试中用 `--rust-first` 交换执行顺序。

```powershell
uv run python scripts/verify_rust_backend.py --history "$env:LOCALAPPDATA\CodexTokenReport\usage.sqlite3" --day 2026-12-15
uv run python scripts/benchmark_scan.py --codex-home "$HOME\.codex"
uv run python scripts/benchmark_scan.py --codex-home "$HOME\.codex" --append-history "$env:LOCALAPPDATA\CodexTokenReport\usage.sqlite3"
```

## 输出速度与模型耗时

用量总览的“按模型统计”表格增加“输出速度（估算）”列, 沿用全局日期与精确时间范围筛选.
悬停数值可查看累计估算耗时、计时覆盖率和计算口径, 不另设速度面板.
速度 = 有计时的请求的 output_tokens 总数 / 这些请求的累计估算秒数, 不对单次速度直接取算术平均.
output_tokens 已包含 reasoning_output_tokens, 不重复相加; 缺少计时的请求同时从分子和分母排除.

这是客户端可观察的请求区间估算, 不是服务端精确推理时间. 第一次请求从 task_started 起计,
后续从上一请求记录或其所有已知工具调用返回起计, 到 token_usage_record 的时间戳为止.
匹配工具结果前的等待及两个回合之间的用户空闲不计入; 排队、重试、网络、本地准备等开销仍在估算中.
缺少起点、工具结果无法匹配、工具未返回时继续生成、时钟倒退或只有 token_count 回退记录的请求不计速度.
计时覆盖率是有可用边界的请求数量 / 总请求数量, 不代表估算精度.

并发请求分别累计耗时, 所以累计模型耗时可能超过钟表经过时间. 每个请求的全部输出和耗时按其完成时间
归入对应时段, 跨小时请求不按秒分摊, 也不将单次请求裁切为区间内的部分.
不同 Fast / Standard 档位、推理强度的请求可能混合, 不应据此认定纯模型解码性能变化.

扫描器升级后会重读仍存在的会话日志回填计时, 同时保留已采集用量和耗时.
无法从已删除的源日志补齐计时. 原始 Codex 日志只读访问.
