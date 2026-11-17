import json
import socket
import subprocess
import sys
import time
from dataclasses import replace
from urllib.request import urlopen

import pytest

from codex_token_report import cli, desktop, instance, tray
from codex_token_report.config import Settings


@pytest.mark.parametrize(("mode", "open_browser"), [
    ("cli", True), ("cli", False), ("tray", True), ("tray", False), ("desktop", True),
])
def test_duplicate_startup_reuses_actual_url_without_creating_service(
    tmp_path, monkeypatch, mode, open_browser,
):
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path / "data", port=28765)
    actual = replace(settings, port=20007)
    opened = []
    monkeypatch.setattr(instance.webbrowser, "open", opened.append)
    monkeypatch.setattr(Settings, "from_env", classmethod(lambda _: settings))

    def fail(*_, **kwargs):
        pytest.fail("duplicate startup must not bind, scan, or create a tray")

    for module in (cli, tray, desktop):
        monkeypatch.setattr(module, "create_app", fail)
        monkeypatch.setattr(module, "bind_server", fail)
    monkeypatch.setattr(tray, "_create_icon", fail)
    with instance.single_instance(settings, open_browser=False) as owner:
        owner.publish(actual)
        if mode == "cli":
            monkeypatch.setattr(sys, "argv", [
                "codex-token-report", "--port", "30000",
                *([] if open_browser else ["--no-browser"]),
            ])
            cli.main()
        elif mode == "tray":
            tray.run_tray(replace(settings, port=30000), open_browser=open_browser)
        else:
            desktop.main()
        assert owner.running_url() == "http://127.0.0.1:20007"
        assert opened == (["http://127.0.0.1:20007"] if open_browser else [])
    assert not (settings.data_dir / ".instance.json").exists()


def test_different_data_directories_can_run_independently(tmp_path):
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path / "first")
    other = replace(settings, data_dir=tmp_path / "second")
    with (
        instance.single_instance(settings, open_browser=False) as first,
        instance.single_instance(other, open_browser=False) as second,
    ):
        assert first is not None and second is not None


def test_exception_releases_lock_and_stale_metadata_does_not_block_restart(tmp_path):
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path)
    with (
        pytest.raises(RuntimeError, match="failure"),
        instance.single_instance(settings, open_browser=False) as owner,
    ):
        owner.publish(settings)
        raise RuntimeError("failure")
    ready = tmp_path / ".instance.json"
    assert not ready.exists()
    ready.write_text('{"url": "http://127.0.0.1:12345"}', encoding="utf-8")
    with instance.single_instance(settings, open_browser=False) as restarted:
        assert restarted is not None
        assert not ready.exists()


def test_unready_owner_times_out_without_starting_another_instance(tmp_path, monkeypatch):
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path)
    opened = []
    monkeypatch.setattr(instance.webbrowser, "open", opened.append)
    with instance.single_instance(settings, open_browser=False) as owner:
        owner.ready_path.write_text("incomplete metadata", encoding="utf-8")
        with pytest.raises(RuntimeError, match="已有实例"), instance.single_instance(
            settings, timeout=0,
        ):
            pytest.fail("must not create a second instance")
        owner.publish(settings)
        with instance.single_instance(settings) as duplicate:
            assert duplicate is None
        assert opened == ["http://127.0.0.1:8765"]


def test_separate_process_waits_for_owner_to_finish_startup(tmp_path):
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path)
    script = """
import json
import sys
from pathlib import Path
from codex_token_report.config import Settings
from codex_token_report import instance
directory = Path(sys.argv[1])
settings = Settings(codex_home=directory, data_dir=directory, port=30000)
opened = []
instance.webbrowser.open = opened.append
(directory / 'contender-started').touch()
with instance.single_instance(settings, timeout=5) as owner:
    print(json.dumps({'owner': owner is not None, 'opened': opened}), flush=True)
"""
    with instance.single_instance(settings, open_browser=False) as owner:
        child = subprocess.Popen(
            [sys.executable, "-c", script, str(tmp_path)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        try:
            deadline = time.monotonic() + 5
            while not (tmp_path / "contender-started").exists():
                assert child.poll() is None
                assert time.monotonic() < deadline
                time.sleep(0.01)
            # The other process must wait, even though no address is published yet.
            time.sleep(0.2)
            assert child.poll() is None
            owner.publish(replace(settings, port=20009))
            stdout, stderr = child.communicate(timeout=5)
            assert child.returncode == 0, stderr
            assert json.loads(stdout) == {"owner": False, "opened": ["http://127.0.0.1:20009"]}
        finally:
            if child.poll() is None:
                child.kill()
            child.communicate(timeout=5)


def test_killed_process_releases_native_lock_without_manual_cleanup(tmp_path):
    script = """
import sys
from pathlib import Path
from codex_token_report.config import Settings
from codex_token_report.instance import single_instance
directory = Path(sys.argv[1])
settings = Settings(codex_home=directory, data_dir=directory)
with single_instance(settings, open_browser=False) as owner:
    owner.publish(settings)
    (directory / 'owner-started').touch()
    sys.stdin.read(1)
"""
    child = subprocess.Popen(
        [sys.executable, "-c", script, str(tmp_path)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    try:
        deadline = time.monotonic() + 5
        while not (tmp_path / "owner-started").exists():
            assert child.poll() is None
            assert time.monotonic() < deadline
            time.sleep(0.01)
        child.kill()
        child.communicate(timeout=5)
        assert (tmp_path / ".instance.json").exists()
        settings = Settings(codex_home=tmp_path, data_dir=tmp_path)
        with instance.single_instance(settings, open_browser=False) as restarted:
            assert restarted is not None
            assert not restarted.ready_path.exists()
    finally:
        if child.poll() is None:
            child.kill()
        child.communicate(timeout=5)


def test_two_cli_processes_reuse_live_service_after_port_fallback(tmp_path):
    script = """
import json
import sys
from pathlib import Path
from fastapi import FastAPI
from codex_token_report import cli
from codex_token_report.config import Settings
directory, port, mode = Path(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
settings = Settings(codex_home=directory, data_dir=directory, port=port)
cli.Settings.from_env = classmethod(lambda _: settings)
application = FastAPI()
application.get('/health')(lambda: {'status': 'ok'})
def create_app(settings):
    if mode == 'duplicate':
        raise RuntimeError('duplicate tried to create another service')
    return application
cli.create_app = create_app
cli.webbrowser.open = lambda url: print(json.dumps({'url': url}), flush=True)
sys.argv = ['codex-token-report'] + (['--no-browser'] if mode == 'primary' else [])
cli.main()
"""
    with socket.socket() as occupied:
        occupied.bind(("127.0.0.1", 0))
        occupied.listen()
        preferred = occupied.getsockname()[1]
        primary = subprocess.Popen(
            [sys.executable, "-c", script, str(tmp_path), str(preferred), "primary"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        try:
            deadline = time.monotonic() + 8
            ready = tmp_path / ".instance.json"
            while not ready.exists():
                assert primary.poll() is None
                assert time.monotonic() < deadline
                time.sleep(0.02)
            metadata = json.loads(ready.read_text(encoding="utf-8"))
            actual_port = int(metadata["url"].rsplit(":", 1)[1])
            assert actual_port >= 20001 and actual_port != preferred
            duplicate = subprocess.run(
                [sys.executable, "-c", script, str(tmp_path), "30000", "duplicate"],
                capture_output=True, text=True, timeout=8, check=True,
            )
            assert json.loads(duplicate.stdout) == {"url": metadata["url"]}
            assert primary.poll() is None
            assert json.loads(ready.read_text(encoding="utf-8")) == metadata
            with urlopen(f"{metadata['url']}/health", timeout=2) as response:
                assert json.load(response) == {"status": "ok"}
        finally:
            if primary.poll() is None:
                primary.kill()
            primary.communicate(timeout=5)
