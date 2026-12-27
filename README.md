# Codex Token Report

只读扫描本机 Codex 日志，在桌面查看 Token 用量、成本估算、项目与会话统计、账号额度和重置历史。统计保存在本地，源日志清理后仍可查看已采集的记录。部分计算参考 [CodexBar](https://github.com/steipete/CodexBar)。

## 原生桌面版

`feat/native-gui` 使用 GPUI Kit 绘制窗口，直接调用 Rust 后端。运行时无需浏览器、WebView 或本地 HTTP 服务。首次使用前，请先退出共用数据目录的旧托盘或网页服务。

安装 Rustup 和平台编译工具后，在仓库根目录运行以下命令。`gui` 目录单独指定 Rust 1.101.0。

```powershell
cd gui
cargo build --release --locked
./target/release/codex-report-gui.exe
```

macOS 和 Linux 使用 `./target/release/codex-report-gui`。Windows 和 macOS 默认在关闭窗口后保留托盘，使用 `--no-tray` 可随最后一个窗口退出。Linux 默认随窗口退出。可用 `--offline` 停止在线价格刷新和实时额度查询。

桌面端沿用原有 SQLite 数据库和日志目录设置。独立试用、快捷面板、平台依赖与测试步骤见[桌面版说明](gui/README.md)。以下保留 Web 版说明，供迁移时对照。

Windows 本机实测，优化 SQLite 写入后，首次导入 2.20 GB 日志的中位耗时从 10.23 秒降至 5.37 秒。进一步并行遍历目录后，在约 16 万条用量的历史库副本上，追加 1 条记录的手动扫描请求从 120 毫秒降至 64 毫秒。详见[性能对照和复现命令](docs/details.md#扫描性能对照)。

## Web 版安装与启动

后端使用 Rust，原来的 React 界面随程序一起打包。运行编译好的程序无需 Python、Node.js 或独立的 SQLite 服务。
从源码构建需要 Rust 1.91+ 和对应平台的编译工具链。在仓库根目录运行下面的命令。

```powershell
cargo build --manifest-path backend/Cargo.toml --locked --release --features desktop
./backend/target/release/codex-token-report.exe --port 8765 --tray
```

macOS 使用不带 `.exe` 后缀的程序。Linux 网页模式省略 `--features desktop` 和 `--tray`，图形环境的编译选项见[托盘说明](docs/details.md#托盘与后台运行)。

**从 Python 版升级**时，先退出旧托盘或网页服务，保留原数据目录。第一次打开已有的统计库时，程序会先在该目录的 `backups/` 下生成并检查 SQLite 备份，再复用 `usage.sqlite3`。请预留一份数据库的磁盘空间。备份或检查失败会中止启动。无需清库或重新导入历史日志。

源码目录里的 `uv run codex-token-report`、`python -m codex_token_report.cli` 和旧托盘快捷方式会调用 Rust 程序。首次找不到程序时会尝试用 Cargo 构建。也可用 `CODEX_TOKEN_REPORT_BIN` 指向自行编译的可执行文件。单独安装的旧式 Python wheel 没有 Rust 源码和程序，未指定可执行文件时仍使用 Python。

**所有参数均可选**。不加参数时以普通网页模式启动并自动打开浏览器。

| 参数 | 默认值 | 作用 |
| --- | --- | --- |
| `--host 地址` | `127.0.0.1` | 网页服务监听地址. |
| `--port 端口` | `8765` | 首选端口; 被占用或禁止绑定时, 从 `20001` 起依次尝试可用端口. |
| `--tray` | 不启用 | 启用系统托盘 / 菜单栏图标. |
| `--desktop` | 不启用 | 用系统 WebView 打开独立窗口，需启用 desktop 构建选项。 |
| `--offline` | 不启用 | 禁用在线价格更新和实时账号 RPC，仍可扫描本机日志、查看已存报表与额度历史。 |
| `--no-browser` | 不启用 | 启动时不自动打开网页, 仍可手动打开. |
| `--codex-home 路径` | 已保存的目录; 首次使用为用户主目录下的 `.codex` | 指定 Codex 日志目录. |
| `--data-dir 路径` | Windows: `$env:LOCALAPPDATA\CodexTokenReport`; macOS / Linux: `~/.local/share/codex-token-report` | 指定统计数据库等应用数据的保存目录. |
| `--timezone 时区` | `Asia/Taipei` | 统计使用的 IANA 时区, 如 `Asia/Shanghai`. |
| `--scan-interval-minutes 分钟` | `60` | 日志变化会触发扫描并更新打开的用量报表。此参数设定定时补扫间隔，`0` 关闭两种后台扫描。 |
| `--scan-only` | 不启用 | 只扫描一次后退出, 不启动网页或托盘; 优先于 `--tray`. |
| `-h` / `--help` | 不启用 | 显示帮助后退出. |

## 更新

退出服务后重新运行上面的 Cargo 构建命令，再启动程序。旧启动命令会复用已有的 release 文件。若修改了 React 源码，先[重新构建前端](docs/details.md#前端构建与更新)，再编译 Rust，以更新内嵌文件。

## 额度换算

在额度换算页标题右侧选择「美元」或「credit」，当前周期、历史周期和读数明细会一起切换。在 credit 视图展开「等价 credit 与模型权重」可查看本账号的拟合结果。

## 更多说明

- [使用与统计说明](docs/details.md): 价格与档位规则、额度采样、数据目录、更多启动方式及开发命令.
- [前端开发说明](frontend/README.md)

许可证: [GPL-3.0-only](LICENSE).
