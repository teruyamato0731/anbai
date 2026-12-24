"""Check the mixed-status demo using the real image, with no writes."""
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import termios
import time

from tui_write import Screen


def demo():
    master, slave = pty.openpty()
    screen = Screen(110, 26)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 110, 0, 0))
    initial = termios.tcgetattr(slave)
    child = subprocess.Popen(
        ["/usr/local/bin/anbai-demo", "statuses"], stdin=slave, stdout=slave,
        stderr=slave, env={**os.environ, "TERM": "xterm-256color"},
    )
    transcript = bytearray()
    answered = 0

    def pump():
        nonlocal answered
        if not select.select([master], [], [], 0.1)[0]:
            return
        try:
            data = os.read(master, 8192)
        except OSError as exc:
            if exc.errno == errno.EIO:
                return
            raise
        transcript.extend(data)
        screen.feed(data)
        queries = transcript.count(b"\x1b[6n")
        while answered < queries:
            os.write(master, b"\x1b[1;1R")
            answered += 1

    def wait(predicate):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            pump()
            if predicate():
                return
            if child.poll() is not None and not select.select([master], [], [], 0)[0]:
                break
        raise AssertionError(f"Unexpected screen: {screen.text()}\n{transcript[-3000:]!r}")

    def ready():
        text = screen.text()
        # Supports both the expanded and compact status columns.
        expected = {
            "enabled": ("same", "="),
            "gain": ("different", "*"),
            "label": ("type_mismatch", "!"),
            "old_setting": ("file_only", "<"),
            "use_sim_time": ("live_only", ">"),
        }
        rows = [row.split() for row in text.splitlines()]
        return "a: apply" in text.lower() and all(
            any(name in row and row.index(name) + 1 < len(row)
                and row[row.index(name) + 1] in statuses for row in rows)
            for name, statuses in expected.items()
        ) and any("gain" in row and "1.25" in row for row in rows)

    def rejected():
        return "Plan rejected; no write" in " ".join(screen.text().split())

    try:
        wait(ready)
        for key in (b"a", b"s"):
            os.write(master, key)
            wait(rejected)
            assert "CONFIRM" not in screen.text()
            os.write(master, b"r")
            wait(ready)
        os.write(master, b"q")
        marker = b"=== Final demo YAML (disposable) ==="
        wait(lambda: marker in transcript)
        assert child.wait(timeout=5) == 0
        pump()
        assert termios.tcgetattr(slave) == initial
        actual = bytes(transcript).split(marker, 1)[1].replace(b"\r\n", b"\n").lstrip(b"\n")
        expected = Path("/opt/anbai-demo/robot-statuses.yaml").read_bytes()
        assert actual == expected, actual
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
        os.close(master)
        os.close(slave)


if __name__ == "__main__":
    assert os.getuid() != 0, "demo runs as root"
    demo()
    print("ANBAI_DEMO_STATUSES_PASS")
