"""Plan a native release from a tag or a GUI version change on master."""

import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

GUI = Path(__file__).resolve().parents[1] / "gui"


def version(text: str) -> str:
    value = tomllib.loads(text)["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", value):
        raise ValueError(f"Unsupported GUI version {value!r}")
    return value


def release_tag(current: str) -> str:
    if os.environ["GITHUB_EVENT_NAME"] == "workflow_dispatch":
        return f"v{current}"  # Only build artifacts.
    ref = os.environ["GITHUB_REF"]
    if ref.startswith("refs/tags/"):
        if ref != f"refs/tags/v{current}":
            raise ValueError(f"{ref} must match gui/Cargo.toml (v{current})")
    elif ref == "refs/heads/master":
        before = os.environ["BEFORE"]
        if not before.strip("0"):
            return ""
        old = subprocess.check_output(
            ["git", "show", f"{before}:gui/Cargo.toml"], text=True, encoding="utf-8"
        )
        if version(old) == current:
            return ""
    else:
        return ""
    return f"v{current}"


def sync_lock(path: Path, current: str) -> None:
    # Allow a version-only edit. Never unlock or refresh dependency versions.
    text = path.read_text(encoding="utf-8")
    patched, count = re.subn(
        r'(?m)^name = "codex-report-gui"\nversion = "[^"]+"$',
        f'name = "codex-report-gui"\nversion = "{current}"',
        text,
    )
    if count != 1:
        raise ValueError("Expected one codex-report-gui package in gui/Cargo.lock")
    if patched != text:
        path.write_text(patched, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    current = version((GUI / "Cargo.toml").read_text(encoding="utf-8"))
    if sys.argv[1:] == ["--sync-lock"]:
        sync_lock(GUI / "Cargo.lock", current)
    else:
        print(release_tag(current))
