"""Run the Rust release from a checkout, retaining Python for standalone wheels."""

import os
import subprocess
import sys
from pathlib import Path


def _script_path() -> Path:
    path = Path(getattr(sys.modules["__main__"], "__file__", None) or "")
    # pip and uv on Windows run an embedded zip as command.exe/__main__.py.
    return path.parent if path.name == "__main__.py" and path.parent.suffix == ".exe" else path


def is_console_script(command: str) -> bool:
    """Recognize wrappers installed before the launcher entry points changed."""
    return _script_path().name.lower() in {
        command, f"{command}.exe", f"{command}-script.py", f"{command}-script.pyw",
    }


def _stdio() -> dict:
    if sys.platform == "win32" and (
        Path(sys.executable).stem.lower() == "pythonw"
        or (sys.stdout is None and sys.stderr is None)
    ):
        return {
            "creationflags": subprocess.CREATE_NO_WINDOW,
            "stdin": subprocess.DEVNULL,
            "stdout": subprocess.DEVNULL,
            "stderr": subprocess.DEVNULL,
        }
    return {}


def _binary() -> Path | None:
    configured = os.environ.get("CODEX_TOKEN_REPORT_BIN")
    if configured:
        path = Path(configured).expanduser().resolve()
        if not path.is_file() or path == _script_path().resolve():
            raise SystemExit(f"CODEX_TOKEN_REPORT_BIN 应指向 Rust 可执行文件：{path}")
        return path

    source = Path(__file__).resolve().parent.parent
    backend = source.parent / "backend"
    if source.name != "src" or not (backend / "Cargo.toml").is_file():
        return None

    target = backend / (os.environ.get("CARGO_TARGET_DIR") or "target")
    name = "codex-token-report.exe" if sys.platform == "win32" else "codex-token-report"
    binary = target / "release" / name
    if not binary.is_file():
        command = ["cargo", "build", "--release", "--locked", "--target-dir", str(target)]
        if sys.platform in {"win32", "darwin"}:
            command.extend(["--features", "desktop"])
        try:
            subprocess.run(command, cwd=backend, check=True, **_stdio())
        except (OSError, subprocess.CalledProcessError) as exc:
            raise SystemExit(
                f"Rust 后端构建失败，请检查 Cargo 或设置 CODEX_TOKEN_REPORT_BIN。{exc}"
            ) from exc
    return binary


def _run(*, desktop: bool) -> int:
    binary = _binary()
    if binary is None:
        if desktop:
            from .desktop import _python_main
        else:
            from .cli import _python_main
        _python_main()
        return 0

    args = sys.argv[1:]
    if desktop and "--desktop" not in args:
        args.insert(0, "--desktop")
    command = [str(binary), *args]
    try:
        if sys.platform != "win32":
            os.execv(binary, command)
        # On Windows execv would return control to the caller immediately.
        with subprocess.Popen(command, **_stdio()) as child:
            try:
                return child.wait()
            except KeyboardInterrupt:
                # Both processes received Ctrl+C. Allow Rust to finish its shutdown.
                return child.wait()
    except OSError as exc:
        raise SystemExit(f"无法运行 Rust 后端 {binary}。{exc}") from exc


def main() -> int:
    return _run(desktop=False)


def desktop_main() -> int:
    return _run(desktop=True)
