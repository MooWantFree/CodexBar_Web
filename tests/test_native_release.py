from pathlib import Path
from unittest.mock import patch

import pytest


@pytest.fixture
def native(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[1] / "scripts"))
    import native_release

    return native_release


def test_only_a_gui_version_change_on_master_triggers_auto_release(monkeypatch, native):
    monkeypatch.setenv("GITHUB_EVENT_NAME", "push")
    monkeypatch.setenv("GITHUB_REF", "refs/heads/master")
    monkeypatch.setenv("BEFORE", "a" * 40)
    old = '[package]\nversion = "0.0.1"\n[dependencies]\nserde = "1"\n'
    with patch.object(native.subprocess, "check_output", return_value=old):
        assert native.release_tag("0.0.1") == ""
        assert native.release_tag("0.0.2") == "v0.0.2"
        assert native.release_tag("0.0.2-rc.1") == "v0.0.2-rc.1"
    monkeypatch.setenv("GITHUB_REF", "refs/heads/feature")
    assert native.release_tag("0.0.2") == ""


def test_explicit_tag_must_match_and_can_rebuild_the_same_version(monkeypatch, native):
    monkeypatch.setenv("GITHUB_EVENT_NAME", "push")
    monkeypatch.setenv("GITHUB_REF", "refs/tags/v0.0.1")
    assert native.release_tag("0.0.1") == "v0.0.1"
    with pytest.raises(ValueError, match="must match"):
        native.release_tag("0.0.2")
    with pytest.raises(ValueError, match="Unsupported"):
        native.version('[package]\nversion = "0.0.1/other"')


def test_version_only_lock_sync_preserves_dependencies(tmp_path: Path, native):
    lock = tmp_path / "Cargo.lock"
    deps = '\n[[package]]\nname = "serde"\nversion = "1.2.3"\n'
    package = '[[package]]\nname = "codex-report-gui"\nversion = "0.0.1"\n'
    lock.write_text(package + deps, encoding="utf-8")
    native.sync_lock(lock, "0.0.2-rc.1")
    assert lock.read_text(encoding="utf-8") == package.replace("0.0.1", "0.0.2-rc.1") + deps
    lock.write_text(deps, encoding="utf-8")
    with pytest.raises(ValueError, match="Expected one"):
        native.sync_lock(lock, "1.0.0")
