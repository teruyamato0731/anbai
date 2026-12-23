"""Verify the read-only TUI through a PTY and a disposable ROS fixture."""
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time

TARGET = "/test/controller"


def fetch():
    return subprocess.check_output(["/anbai", "fetch", TARGET], text=True, timeout=15)


def tui(path, quit_key, refresh=False):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 110, 0, 0))
    initial = termios.tcgetattr(slave)
    process = subprocess.Popen(
        ["/anbai", "tui", str(path), TARGET], stdin=slave, stdout=slave, stderr=slave,
        env={**os.environ, "TERM": "xterm-256color"},
    )
    transcript = bytearray()

    def wait_for(*tokens):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if all(token in transcript for token in tokens):
                return
            if select.select([master], [], [], 0.1)[0]:
                try:
                    transcript.extend(os.read(master, 8192))
                except OSError as exc:
                    if exc.errno == errno.EIO:
                        break
                    raise
            if all(token in transcript for token in tokens):
                return
            if process.poll() is not None and not select.select([master], [], [], 0)[0]:
                break
        raise AssertionError(f"Missing {tokens!r}: {transcript!r}")

    def press(key):
        transcript.clear()
        os.write(master, key)

    try:
        wait_for(b"READ-ONLY", b"Snapshot ready", b"File YAML", b"Live ROS",
                 b"double:1.0", b"double:1.25", b"type_mismatch", b"file_only", b"live_only")
        if refresh:
            original = path.read_bytes()
            modified = original.replace(b"gain: 1.0", b"gain: 3.5")
            path.write_bytes(modified)
            press(b"r")
            wait_for(b"Snapshot ready", b"double:3.5", b"double:1.25")
            assert path.read_bytes() == modified
            invalid = b"/**:\n  ros__parameters:\n    gain: 3.5\n"
            path.write_bytes(invalid)
            press(b"r")
            wait_for(b"Error (stale snapshot)", b"double:3.5", b"double:1.25")
            assert path.read_bytes() == invalid
            path.write_bytes(original)
            press(b"r")
            wait_for(b"Snapshot ready", b"double:1.0", b"double:1.25")
            assert path.read_bytes() == original
        press(quit_key)
        wait_for(b"\x1b[?1049l")
        assert process.wait(timeout=5) == 0
        assert termios.tcgetattr(slave) == initial, "terminal flags not restored"
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)
        os.close(slave)


def test():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "robot.yaml"
        source = (
            b"/test/controller:\n  ros__parameters:\n"
            b"    gain: 1.0\n    count: \"-3\"\n    enabled: true\n    file_extra: 5\n"
        )
        path.write_bytes(source)
        before = fetch()
        tui(path, b"q", refresh=True)
        tui(path, b"\x03")
        assert fetch() == before
        assert path.read_bytes() == source
        result = subprocess.run(["/anbai", "tui", str(path), TARGET], stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=3)
        assert result.returncode == 1 and b"TUI requires a terminal" in result.stderr
        assert not result.stdout
    print("ANBAI_TUI_SMOKE_PASS")


if __name__ == "__main__":
    fixture = subprocess.Popen([sys.executable, "-u", "/tests/fixture.py"], stdout=subprocess.PIPE, text=True)
    try:
        assert select.select([fixture.stdout], [], [], 15)[0], "fixture startup timeout"
        assert fixture.stdout.readline().strip() == "FIXTURE_READY"
        test()
    finally:
        fixture.kill()
        fixture.wait()
