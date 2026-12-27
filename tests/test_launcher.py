import os
import subprocess
import sys
from pathlib import Path
from unittest.mock import MagicMock

import pytest

from codex_token_report import cli, desktop, launcher


@pytest.fixture
def checkout(tmp_path, monkeypatch):
    monkeypatch.delenv("CODEX_TOKEN_REPORT_BIN", raising=False)
    monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    monkeypatch.setattr(launcher, "__file__", str(tmp_path / "src/codex_token_report/launcher.py"))
    backend = tmp_path / "backend"
    backend.mkdir()
    (backend / "Cargo.toml").touch()
    return backend


@pytest.mark.parametrize("platform", ["win32", "darwin", "linux"])
def test_build_only_if_missing(checkout, monkeypatch, platform):
    monkeypatch.setattr(sys, "platform", platform)
    name = "codex-token-report.exe" if platform == "win32" else "codex-token-report"
    binary = checkout / "target" / "release" / name
    builds = []

    def build(command, *, cwd, check, **kwargs):
        assert cwd == checkout and check
        assert command[:4] == ["cargo", "build", "--release", "--locked"]
        assert ("desktop" in command) == (platform != "linux")
        builds.append(command)
        binary.parent.mkdir(parents=True)
        binary.touch()

    monkeypatch.setattr(subprocess, "run", build)
    assert launcher._binary() == binary
    assert launcher._binary() == binary
    assert len(builds) == 1


def test_custom_release_location_and_missing_override(checkout, monkeypatch):
    binary = checkout / "custom target" / "release" / (
        "codex-token-report.exe" if sys.platform == "win32" else "codex-token-report"
    )
    binary.parent.mkdir(parents=True)
    binary.touch()
    monkeypatch.setenv("CARGO_TARGET_DIR", "custom target")
    assert launcher._binary() == binary
    monkeypatch.setenv("CODEX_TOKEN_REPORT_BIN", str(checkout / "missing"))
    with pytest.raises(SystemExit, match="CODEX_TOKEN_REPORT_BIN"):
        launcher.main()


def test_failed_build_keeps_the_error(checkout, monkeypatch):
    def failed_build(*args, **kwargs):
        raise FileNotFoundError("cargo")

    monkeypatch.setattr(subprocess, "run", failed_build)
    with pytest.raises(SystemExit, match="CODEX_TOKEN_REPORT_BIN"):
        launcher.main()


def test_override_cannot_relaunch_the_console_script(tmp_path, monkeypatch):
    wrapper = tmp_path / "codex-token-report.exe"
    wrapper.touch()
    monkeypatch.setattr(sys.modules["__main__"], "__file__", str(wrapper / "__main__.py"))
    monkeypatch.setenv("CODEX_TOKEN_REPORT_BIN", str(wrapper))
    with pytest.raises(SystemExit, match="CODEX_TOKEN_REPORT_BIN"):
        launcher.main()


@pytest.mark.parametrize("module", ["codex_token_report", "codex_token_report.cli"])
def test_module_forwards_to_explicit_binary(module, tmp_path):
    # Use a harmless executable so this never starts a dashboard or reads logs.
    env = {
        **os.environ,
        "PYTHONPATH": str(Path(launcher.__file__).resolve().parents[1]),
        "CODEX_TOKEN_REPORT_BIN": sys.executable,
        "CODEX_HOME": str(tmp_path / "home"),
        "CODEX_TOKEN_REPORT_DATA_DIR": str(tmp_path / "data"),
    }
    result = subprocess.run(
        [sys.executable, "-m", module, "--version"],
        cwd=tmp_path, env=env, capture_output=True, text=True, check=True,
    )
    assert result.stdout.startswith("Python ")


@pytest.mark.parametrize(("entry", "module", "extra"), [
    ("bin/codex-token-report", cli, []),
    ("Scripts/codex-token-report.exe/__main__.py", cli, []),
    ("Scripts/codex-token-report-desktop-script.pyw", desktop, ["--desktop"]),
    ("Scripts/codex-token-report-desktop.exe/__main__.py", desktop, ["--desktop"]),
])
def test_old_console_scripts(entry, module, extra, tmp_path, monkeypatch):
    monkeypatch.setattr(sys.modules["__main__"], "__file__", str(tmp_path / entry))
    monkeypatch.setattr(sys, "platform", "win32")
    binary = tmp_path / "a release.exe"
    binary.touch()
    monkeypatch.setenv("CODEX_TOKEN_REPORT_BIN", str(binary))
    args = ["--data-dir", "path with spaces", "--offline"]
    monkeypatch.setattr(sys, "argv", ["command", *args])
    spawn = MagicMock()
    spawn.return_value.__enter__.return_value.wait.return_value = 17
    monkeypatch.setattr(subprocess, "Popen", spawn)
    with pytest.raises(SystemExit) as result:
        module.main()
    assert result.value.code == 17
    assert spawn.call_args.args[0] == [str(binary.resolve()), *extra, *args]


def test_pythonw_tray_has_no_console(monkeypatch):
    monkeypatch.setattr(sys, "platform", "win32")
    monkeypatch.setattr(subprocess, "CREATE_NO_WINDOW", 0x08000000, raising=False)
    monkeypatch.setattr(sys, "executable", "pythonw.exe")
    monkeypatch.setattr(launcher, "_binary", lambda: Path("report.exe"))
    monkeypatch.setattr(sys, "argv", ["launcher", "--tray", "--port", "28765"])
    spawn = MagicMock()
    spawn.return_value.__enter__.return_value.wait.side_effect = [KeyboardInterrupt, 0]
    monkeypatch.setattr(subprocess, "Popen", spawn)
    assert launcher.main() == 0
    spawn.assert_called_once_with(
        ["report.exe", "--tray", "--port", "28765"],
        creationflags=subprocess.CREATE_NO_WINDOW,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )


@pytest.mark.parametrize(("start", "module"), [
    (launcher.main, cli), (launcher.desktop_main, desktop),
])
def test_standalone_wheel_uses_python_without_binary(tmp_path, monkeypatch, start, module):
    monkeypatch.delenv("CODEX_TOKEN_REPORT_BIN", raising=False)
    wheel_module = tmp_path / "site-packages/codex_token_report/launcher.py"
    monkeypatch.setattr(launcher, "__file__", str(wheel_module))
    fallback = MagicMock()
    monkeypatch.setattr(module, "_python_main", fallback)
    assert start() == 0
    fallback.assert_called_once_with()
