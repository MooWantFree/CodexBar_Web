# Codex Report 桌面版

原生窗口使用 GPUI Kit，扫描、定价、额度和报表共用 [Rust 后端](../backend/src/lib.rs)。程序直接读取本机日志与 SQLite，不启动 HTTP 服务。导出文件与 Web 端使用同一份 CSV 生成逻辑。

## 构建

安装 Rustup 和 [GPUI Kit 对应平台的编译依赖](https://gpui-kit.com/docs/installation/)。Windows 使用 MSVC 工具链、Windows SDK 和 CMake。macOS 需要 Xcode 工具链。Linux 需要图形开发库以及可用的图形会话和 Vulkan 驱动。

在本目录运行以下命令。Rustup 使用 [rust-toolchain.toml](rust-toolchain.toml) 指定的 1.101.0 工具链，不影响仓库其他目录的默认版本。

```sh
cargo build --release --locked
```

Windows 运行 `./target/release/codex-report-gui.exe`。macOS 和 Linux 运行 `./target/release/codex-report-gui`。也可以在仓库根目录使用 `cargo +1.101.0 build --locked --release --manifest-path gui/Cargo.toml`。

Windows 构建会把 16 到 256 像素的多尺寸图标嵌入可执行文件。任务栏、窗口切换器和托盘共用蓝色柱状图标，无需额外分发图标文件。

## 首次使用

退出使用同一数据目录的旧版程序，再启动桌面版。启动时会复用后端的数据库检查与迁移备份流程。重复启动会唤起已有窗口。旧 Web 服务占用数据目录时，桌面端会提示先退出服务，避免两个进程同时管理同一统计库。

若想独立试用，可以在本目录运行以下命令。此命令使用独立统计库，读取本机已有 Codex 日志。要使用测试日志，可另加 `--codex-home` 指向含有 `sessions` 子目录的测试目录。

```powershell
./target/release/codex-report-gui.exe --offline --no-tray --data-dir ./target/trial-data
```

| 参数 | 行为 |
| --- | --- |
| `--no-tray` | 关闭最后一个窗口后退出进程 |
| `--tray` | 启用托盘并隐藏主窗口。Linux 需要支持 StatusNotifierItem 的桌面环境 |
| `--offline` | 关闭在线价格刷新与 Codex 实时额度读取，已有历史仍可查看 |
| `--codex-home PATH` | 仅本次启动指定 Codex 目录，优先于已保存设置和 `CODEX_HOME` |
| `--data-dir PATH` | 指定统计库和界面偏好所在目录，也可设置 `CODEX_TOKEN_REPORT_DATA_DIR` |
| `--timezone ZONE` | 指定报表时区，默认 `Asia/Taipei`，也可设置 `CODEX_TOKEN_REPORT_TIMEZONE` |
| `--scan-interval-minutes N` | 默认 60 分钟。设为 0 关闭周期扫描和日志监听，仍会在启动时扫描 |
| `--scan-only` | 扫描一次并退出，不创建窗口 |

界面语言、主题、日期范围、一天开始的时间、窗口位置、分栏宽度及表格列设置保存在数据目录的 `desktop.json`。日志目录、代理和手工定价仍由后端保存，使用同一统计库的 Web 版也能读取。

## 交互

- 主窗口把页面标题、扫描状态和窗口按钮合并在顶栏。拖动标题或空白处可以移动窗口，Windows 下双击可最大化或还原。扫描按钮可以直接点击。启用托盘时，关闭主窗口后程序继续在后台运行。
- 总览、每日明细、项目、会话共享时间范围和计价方式。可切换按天或按小时，明细页通过系统保存对话框导出 CSV。
- 点击“自定义”，在同一个日历依次点开始日和结束日，再点“应用”。同一天点两次即可选一天。选“整日”会包含首尾两天，选“指定时间”可分别填写起止时分，包含结束的那一分钟。
- 在设置中调整一天开始的时间，默认按报表时区的 `00:00` 换日。例如设为 `04:30`，3 月 1 日从当天 04:30 算到次日 04:29。快捷日期、整日范围、每日分组、CSV 和托盘概览同步生效。指定的起止时分、请求时间及额度重置时刻保持原值。
- 项目和会话用左右分栏展示。拖动分隔线调整宽度，点击“展开详情”专注查看右侧。会话名前的箭头展开父会话自身和各子会话，点击行切换统计对象。请求明细每页 50 条，按列排序作用于整个查询结果。
- 表格随窗口或分栏宽度调整，首列固定，横向滚动可查看其他列。点击表头可切换排序。拖动表头边缘可保存自定义宽度，在“显示列”中选择“自动列宽”可恢复。复制表格会按显示顺序复制当前页的可见列，列间以制表符分隔。
- `codex-auto-review` 默认按 0 美元计价，旧快照里缺失的价格也按 0 计算。调用次数和 Token 照常统计，手工定价和 credit 估算仍按原规则处理。
- 部分调用缺价时只显示已知金额，表格用警示图标提示，悬停可查看详情，复制时保留缺价提示。全部缺价时显示“未知”。
- 在重置日期页选择两个重置时刻，或选择一个重置时刻和“统计截止点”，即可查看精确区间。起点包含，终点排除。手动修改时间后恢复按分钟筛选。
- 额度换算提供美元与 credit 两种视图。点击历史周期查看读数，在图上移动鼠标，或点击后用左右方向键、Home 和 End 浏览。
- 设置页可切换中、英、日文和深浅主题，选择日志目录、配置代理或编辑模型价格。价格表点击模型行进入编辑和恢复操作。
- Windows 和 macOS 默认保留托盘。Windows 左键点击托盘图标，今日概览会在图标上方弹出，靠近屏幕边缘时自动调整位置。右键菜单里的“今日概览”打开同一弹窗。点击其他窗口或按 Esc 可以收起，后台扫描继续运行。
- 概览显示当天总 Token、输入与输出、调用次数、等价金额和账号额度。悬停在小时柱上可查看该时段用量。右键菜单从点击处向上展开，空间不足时自动换方向。支持方向键或 Tab 选择、回车确认。
- macOS 和 Linux 使用系统菜单，图标显示由系统决定。Linux 默认随窗口退出，可用 `--tray` 开启托盘。设置页也提供今日概览、重新启动和退出。

## 开发与验证

```sh
cargo fmt -- --check
cargo test --locked
cargo build --locked --release
cd ..
cargo test --manifest-path backend/Cargo.toml --locked
```

桌面端使用独立 Cargo 包和锁文件，关闭后端的默认 `web` feature，不需要构建 React。编译时会将 [现有翻译](../frontend/src/locales) 嵌入程序。界面线程只负责窗口状态与展示，数据库和额度请求通过 Tokio 后台任务执行。切换筛选条件或账号时，过期的查询结果会被丢弃。

本次在 Windows 上以模拟日志和离线额度历史检查了桌面交互。macOS、Linux 和真实账号在线刷新仍需实机验证。
