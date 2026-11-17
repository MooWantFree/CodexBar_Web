from __future__ import annotations

import errno
import json
import os
import time
import webbrowser
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path

from .config import Settings
from .server import browser_url


class InstanceLock:
    """An OS-owned lock, independent of the application's selected HTTP port."""

    def __init__(self, data_dir: Path):
        data_dir.mkdir(parents=True, exist_ok=True)
        self.ready_path = data_dir / ".instance.json"
        # Never unlink the lock file: another process may already have it open.
        self.file = (data_dir / ".instance.lock").open("a+b")
        self.file.seek(0, os.SEEK_END)
        if self.file.tell() == 0:
            self.file.write(b"\0")
            self.file.flush()
        self.acquired = False

    def try_acquire(self) -> bool:
        self.file.seek(0)
        try:
            if os.name == "nt":
                import msvcrt

                msvcrt.locking(self.file.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(self.file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            if exc.errno in {errno.EACCES, errno.EAGAIN}:
                return False
            raise
        self.acquired = True
        # A terminated owner may have left its address behind.
        self.ready_path.unlink(missing_ok=True)
        return True

    def publish(self, settings: Settings) -> None:
        """Advertise the actual address only after the HTTP service is ready."""
        if not self.acquired:
            raise RuntimeError("Cannot publish an instance without holding its lock")
        temporary = self.ready_path.with_suffix(".tmp")
        temporary.write_text(
            json.dumps({"pid": os.getpid(), "url": browser_url(settings)}), encoding="utf-8",
        )
        temporary.replace(self.ready_path)

    def running_url(self) -> str | None:
        try:
            metadata = json.loads(self.ready_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return None
        url = metadata.get("url") if isinstance(metadata, dict) else None
        return url if isinstance(url, str) and url.startswith("http://") else None

    def close(self) -> None:
        try:
            if self.acquired:
                self.ready_path.unlink(missing_ok=True)
        finally:
            # Closing the handle releases the native lock, including on crashes.
            self.file.close()
            self.acquired = False


@contextmanager
def single_instance(
    settings: Settings, *, open_browser: bool = True, timeout: float = 30.0,
) -> Iterator[InstanceLock | None]:
    instance = InstanceLock(settings.data_dir)
    try:
        deadline = time.monotonic() + timeout
        while not instance.try_acquire():
            url = instance.running_url()
            if url is not None:
                if open_browser:
                    webbrowser.open(url)
                yield None
                return
            if time.monotonic() >= deadline:
                raise RuntimeError("已有实例仍在启动或退出，请稍后重试。")
            time.sleep(0.1)
        yield instance
    finally:
        instance.close()
