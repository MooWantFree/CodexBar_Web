# Codex Token Report

**简体中文** | [English](README.en.md)

Rust 和 GPUI Kit 构建的原生桌面版.

部分计算参考 [CodexBar](https://github.com/steipete/CodexBar).

只读扫描本机 Codex 日志, 按天或小时查看 Token 用量和 API 等价金额, 也能按模型, 项目和会话查看明细, 追踪账号额度和重置历史.

统计保存在本地, 清理源日志后仍可查看已采集的记录. 金额按 API 单价和 Fast 倍率估算.

![用量总览 (Usage overview), 最近 7 天的 Token 用量, API 等价金额和各模型的调用明细](docs/screenshots/native-overview.png)

## 安装与启动

需要 MSVC, Windows SDK 和 CMake. `gui` 目录已指定 Rust 1.101.0.

```powershell
cd gui
cargo build --release --locked
./target/release/codex-report-gui.exe
```

macOS 和 Linux 运行 `./target/release/codex-report-gui`. Windows 和 macOS 默认在关闭窗口后保留托盘, Linux 默认随窗口退出.

**所有参数均可选**. 不加参数时打开主窗口, 再次启动会唤起已有窗口.

| 参数 | 默认值 | 作用 |
| --- | --- | --- |
| `--tray` | 不启用 | 启动到托盘, 隐藏主窗口. |
| `--no-tray` | 不启用 | 关闭最后一个窗口后退出程序. |
| `--offline` | 不启用 | 关闭在线价格更新和实时额度查询, 仍可扫描日志和查看历史记录. |
| `--codex-home 路径` | 已保存的目录, 首次使用取 `CODEX_HOME` 或 `~/.codex` | 仅本次启动指定 Codex 日志目录. |
| `--data-dir 路径` | Windows 为 `$env:LOCALAPPDATA\CodexTokenReport`, macOS / Linux 为 `~/.local/share/codex-token-report` | 指定统计库 `usage.sqlite3` 和界面设置 `desktop.json` 的保存目录. |
| `--timezone 时区` | `Asia/Taipei` | 指定统计使用的 IANA 时区, 如 `Asia/Shanghai`. |
| `--scan-interval-minutes 分钟` | `60` | 日志变化时自动扫描, 另按此间隔定时补扫. 设为 `0` 关闭两种后台扫描, 启动时仍扫描一次. |
| `--scan-only` | 不启用 | 扫描一次后退出, 不打开窗口或托盘. |
| `-h` / `--help` | 不启用 | 显示帮助后退出. |

macOS 使用不带 `.exe` 后缀的程序. Linux 网页模式省略 `--features desktop` 和 `--tray`, 图形环境的编译选项见[托盘说明](docs/details.md#托盘与后台运行).

## 应用截图

**今日概览 (Today at a glance)**

在 Windows 上左键单击托盘图标

<img src="docs/screenshots/native-today.png" alt="Windows 托盘的今日概览，显示每小时用量、输入、输出和 API 等价金额" width="388">

**会话用量 (Session usage)**

点会话名前的箭头, 可分别查看父会话自身和各个子会话的用量. 选中左侧任意一行, 右侧显示用量趋势和每次调用的模型, 金额及档位.

![展开 Build the search page 后的父子会话与 Standard, Fast 调用明细](docs/screenshots/native-sessions.png)

**重置日期 (Reset history)**

蓝柱表示剩余额度, 橙线表示重置时刻.

![深色主题下的每周额度变化与重置记录, 已选中第一个时间点](docs/screenshots/native-resets.png)

**额度换算 (Quota value)**

在 "USD" 和 "Credits" 之间切换, 查看整周期的额度估算.

![额度换算, 显示本周期已用比例, 整周期美元估算和最近五个周期的读数](docs/screenshots/native-quota-value.png)

## 更多说明

License [GPL-3.0-only](LICENSE). 桌面版使用的 Fluent System Icons 见[图标许可](gui/assets/fluent/LICENSE).
