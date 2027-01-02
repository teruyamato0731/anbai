"""Verify ordinary read/refresh/quit TUI behavior through a PTY and a disposable ROS fixture."""
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import shlex
import struct
import subprocess
import sys
import tempfile
import termios
import time
from tui_write import Screen

TARGET = "/test/controller"


def fetch():
    return subprocess.check_output(["/anbai", "fetch", TARGET], text=True, timeout=15)


def tui(path, quit_key, refresh=False, editor=None, choose=False, target_editor=None, wildcard=None, effective_start=False):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 110, 0, 0))
    initial = termios.tcgetattr(slave)
    env = {**os.environ, "TERM": "xterm-256color"}
    if editor is not None:
        env["VISUAL"] = f"{shlex.quote(sys.executable)} {shlex.quote(str(editor))} --check"
        env["EDITOR"] = "false"
    if target_editor is not None:
        env["VISUAL"] = str(target_editor)
        env["EDITOR"] = "false"
    args = ["/anbai", "tui", str(path)]
    if wildcard is not None:
        args = ["/anbai", "tui", "--file", str(path), "--file", str(wildcard), "--node", TARGET]
    elif not choose:
        args.append(TARGET)
    process = subprocess.Popen(
        args, stdin=slave, stdout=slave, stderr=slave,
        env=env,
    )
    transcript = bytearray()
    screen = Screen(110, 24)
    answered_dsr = 0

    def contains(tokens):
        visible = " ".join(screen.text().split()).encode()
        return bool(transcript) and all(token in (transcript if token.startswith(b"\x1b") else visible) for token in tokens)

    def wait_for(*tokens):
        nonlocal answered_dsr
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if contains(tokens):
                return
            if select.select([master], [], [], 0.1)[0]:
                try:
                    data = os.read(master, 8192)
                    transcript.extend(data)
                    screen.feed(data)
                    # Ratatui clear queries cursor position (DSR). A bare PTY
                    # has no emulator; answer the query so redraw can proceed.
                    queries = transcript.count(b"\x1b[6n")
                    while answered_dsr < queries:
                        os.write(master, b"\x1b[1;1R")
                        answered_dsr += 1
                except OSError as exc:
                    if exc.errno == errno.EIO:
                        break
                    raise
            if contains(tokens):
                return
            if process.poll() is not None and not select.select([master], [], [], 0)[0]:
                break
        raise AssertionError(f"Missing {tokens!r}: {transcript!r}")

    def press(key):
        nonlocal answered_dsr
        transcript.clear()
        answered_dsr = 0
        os.write(master, key)

    try:
        if effective_start:
            original = path.read_bytes()
            before = fetch()
            wait_for(b"Node only", b"Effective YAML", b"3.5", b"1.25")
            press(b"?")
            wait_for(b"Keyboard help", b"Effective YAML: node only", b"Edit YAML")
            press(b"?")
            wait_for(b"Node only", b"Effective YAML")
            if target_editor is not None:
                # Whole-file editor can open without a parameter jump.
                press(b"e")
                wait_for(b"Editor closed", b"Effective YAML", b"3.5")
                assert path.read_bytes() == original and fetch() == before
                # Existing live-only row has no verified source location.
                press(b"/\x15bits\r\r")
                wait_for(b"Details (node only)", b"bits")
                press(b"e")
                wait_for(b"Editor closed", b"parameter location unavailable")
                assert path.read_bytes() == original and fetch() == before
                # Actual source jump is to /test/* (line 6), not /** (line 3).
                press(b"/\x15gain\r\r")
                wait_for(b"Details (node only)", b"Defined by: /test/*", b"3.5")
                press(b"e")
                wait_for(b"Editor closed", b"Effective YAML", b"4.5", b"1.25")
                assert path.read_bytes() == original.replace(b"gain: 3.5", b"gain: 4.5")
                assert fetch() == before
                path.write_bytes(original)
                press(b"r")
                wait_for(b"Refreshing")
                wait_for(b"Effective YAML", b"3.5", b"a: apply")
            press(quit_key)
            wait_for(b"\x1b[?1049l")
            assert process.wait(timeout=5) == 0
            assert termios.tcgetattr(slave) == initial
            assert path.read_bytes() == original and fetch() == before
            return
        if wildcard is not None:
            original = path.read_bytes()
            shared = wildcard.read_bytes()
            before = fetch()
            wait_for(b"All parameters", b"a: apply", b"s: save")
            press(b"1j ")
            wait_for(b"Node only", b"Effective YAML", b"3.5", b"1.25", b"/test/controller")
            assert "/**" not in screen.text(), screen.text()
            press(b"3?")
            wait_for(b"Keyboard help", b"Effective YAML: node only")
            assert "Apply: File" not in screen.text(), screen.text()
            press(b"?/gain\r\r")
            wait_for(b"Details (node only)", b"Effective YAML (double)", b"3.5",
                     b"Defined by: /test/*", b"Shared selector", b"future nodes")
            press(b"v")
            wait_for(b"Details (node only)", b"v: stack", b"Defined by: /test/*",
                     b"Shared selector", b"future nodes")
            press(b"\x1b")
            wait_for(b"Node only", b"Effective YAML")
            assert "CONFIRM" not in screen.text(), screen.text()
            assert wildcard.read_bytes() == shared and fetch() == before
            press(b"1k ")
            # Exact-only files retain their existing first-exact-node
            # selection and Nodes focus. Choose the original target.
            wait_for(b"Space: select", b"100.0", b"99.0")
            press(b"j ")
            wait_for(b"a: apply", b"s: save", b"1.0", b"1.25")
            assert "Node only" not in screen.text(), screen.text()
            press(quit_key)
            wait_for(b"\x1b[?1049l")
            assert process.wait(timeout=5) == 0
            assert termios.tcgetattr(slave) == initial
            assert path.read_bytes() == original and wildcard.read_bytes() == shared and fetch() == before
            return
        fetch_before = fetch() if editor is not None or target_editor is not None else None
        if choose:
            wait_for("[2]─Nodes".encode(), b"/other/controller", b"/test/controller", b"Space: select")
            press(b"j ")
        wait_for(b"All parameters", b"a: apply", b"s: save", b"File", b"YAML", b"Live", b"ROS",
                 b"1.0", b"1.25", b"! count", "↑ file_extra".encode(), "↓ label".encode(), b"* gain")
        press(b"\r")
        wait_for(b"Parameter details", b"bits", b"File YAML (absent)",
                 b"Live ROS (bool_array)", b"[true, false]")
        assert any("File YAML (absent)" in line and "Live ROS (bool_array)" in line
                   for line in screen.text().splitlines()), screen.text()
        press(b"v")
        wait_for(b"Parameter details", b"Live ROS (bool_array)", b"v: side by side")
        assert not any("File YAML (absent)" in line and "Live ROS (bool_array)" in line
                       for line in screen.text().splitlines()), screen.text()
        press(b"v")
        wait_for(b"Parameter details", b"File YAML (absent)", b"Live ROS (bool_array)", b"v: stack")
        assert any("File YAML (absent)" in line and "Live ROS (bool_array)" in line
                   for line in screen.text().splitlines()), screen.text()
        press(b"asrynd\t")
        wait_for(b"Parameter details", b"Live ROS (bool_array)")
        if target_editor is not None:
            original = path.read_bytes()
            press(b"e")
            wait_for(b"Editor closed", b"parameter location unavailable", b"a: apply")
            assert path.read_bytes() == original
            assert fetch_before == fetch()
            press(b"jjjjjjj\r")
            wait_for(b"Parameter details", b"gain", b"File YAML (double)", b"1.0")
            press(b"e")
            wait_for(b"Editor closed", b"3.5", b"1.25", b"a: apply")
            assert path.read_bytes() == original.replace(b"gain: 1.0", b"gain: 3.5")
            assert fetch_before == fetch()
            press(b"\r")
            wait_for(b"Parameter details", b"gain", b"3.5")
            press(b"\r")
            wait_for(b"All parameters", b"3.5", b"1.25")
            path.write_bytes(original)
            press(b"r")
            wait_for(b"Refreshing")
            wait_for(b"a: apply", b"All parameters", b"1.0", b"1.25")
        else:
            press(b"\r")
            wait_for(b"All parameters", b"a: apply", b"s: save")
        press(b"?")
        wait_for(b"Keyboard help", b"Apply: File -> Live", b"Find parameter names", b"Parameter details")
        # The shell command adds a help row; scroll to the last status
        # marker on the 24-row terminal and assert the visible result.
        press(b"jjjjj")
        wait_for(b"Keyboard help", b"Live only")
        press(b"asre\t\r")
        wait_for(b"Keyboard help", b"Live only")
        press(b"?")
        wait_for(b"All parameters", b"a: apply", b"s: save")
        if editor is not None:
            original = path.read_bytes()
            press(b"e")
            wait_for(b"Editor closed", b"3.5", b"1.25", b"a: apply")
            assert path.read_bytes() == original.replace(b"gain: 1.0", b"gain: 3.5")
            assert fetch_before == fetch()
            press(b"e")
            wait_for(b"Editor exited (exit status: 7)", b"1.0", b"1.25", b"a: apply")
            assert path.read_bytes() == original
            assert fetch_before == fetch()
        if refresh:
            original = path.read_bytes()
            live = fetch()
            press(b"/gain")
            wait_for(b"Enter: keep", b"Esc: cancel", b"Ctrl+U: clear", b"Backspace: delete",
                     b"Find: /gain", b"* gain", b"file_extra", b"1 match")
            press(b"asreq123")
            wait_for(b"0 matches", b"file_extra")
            press(b"\x1b")
            wait_for(b"All parameters", b"file_extra", b"a: apply")
            press(b"/GAIN\r")
            wait_for(b"Find: /GAIN", b"* gain", b"file_extra")
            press(b"nN\r")
            wait_for(b"Parameter details", b"gain")
            press(b"\x1b")
            wait_for(b"Find: /GAIN", b"* gain", b"file_extra")
            press(b"/\x15\r")
            wait_for(b"All parameters", b"file_extra", b"a: apply")
            assert path.read_bytes() == original and fetch() == live
            modified = original.replace(b"gain: 1.0", b"gain: 3.5")
            path.write_bytes(modified)
            press(b"r")
            wait_for(b"Refreshing")
            wait_for(b"a: apply", b"s: save", b"3.5", b"1.25")
            assert b"\x1b[2J" not in transcript, "full-screen clear on refresh"
            assert path.read_bytes() == modified
            shared = b"/**:\n  ros__parameters:\n    gain: 2.5\n"
            path.write_bytes(shared)
            press(b"r")
            wait_for(b"Node only", b"Effective YAML", b"2.5", b"1.25")
            assert "s: save" in screen.text(), screen.text()
            press(b"?")
            wait_for(b"Keyboard help", b"Effective YAML: node only")
            press(b"?")
            wait_for(b"Node only", b"Effective YAML")
            assert path.read_bytes() == shared and fetch() == live
            invalid = b"/test/n*:\n  ros__parameters:\n    gain: 3.5\n"
            path.write_bytes(invalid)
            press(b"r")
            wait_for(b"Refreshing")
            wait_for(b"Error", b"stale", b"snapshot", b"2.5", b"1.25")
            assert path.read_bytes() == invalid
            path.write_bytes(original)
            press(b"r")
            wait_for(b"Refreshing")
            wait_for(b"a: apply", b"s: save", b"1.0", b"1.25")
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
        path = Path(directory) / "robot 'test;$.yaml"
        source = (
            b"/test/controller:\n  ros__parameters:\n"
            b"    gain: 1.0\n    count: \"-3\"\n    enabled: true\n    file_extra: 5\n"
            b"/other/controller:\n  ros__parameters:\n    gain: 100.0\n"
        )
        path.write_bytes(source)
        before = fetch()
        editor = Path(directory) / "test editor.py"
        editor.write_text(
            "import sys, termios\n"
            "from pathlib import Path\n"
            "assert sys.argv[1] == '--check'\n"
            "assert len(sys.argv) == 3\n"
            "assert termios.tcgetattr(0)[3] & termios.ICANON\n"
            "assert termios.tcgetattr(0)[3] & termios.ECHO\n"
            f"assert sys.argv[2] == {str(path)!r}\n"
            "path = Path(sys.argv[2])\n"
            "original = path.read_text()\n"
            "if 'gain: 1.0' in original:\n"
            "    path.write_text(original.replace('gain: 1.0', 'gain: 3.5'))\n"
            "else:\n"
            "    path.write_text(original.replace('gain: 3.5', 'gain: 1.0'))\n"
            "    sys.exit(7)\n"
        )
        tui(path, b"q", refresh=True, editor=editor)
        nano = Path(directory) / "nano"
        nano.write_text(
            "#!/usr/bin/env python3\n"
            "import sys, termios\n"
            "from pathlib import Path\n"
            "assert termios.tcgetattr(0)[3] & termios.ICANON\n"
            "assert termios.tcgetattr(0)[3] & termios.ECHO\n"
            f"assert sys.argv[-1] == {str(path)!r}\n"
            "if len(sys.argv) == 2:\n"
            "    sys.exit(0)\n"
            "assert sys.argv[1] == '+3,11' and len(sys.argv) == 3\n"
            "path = Path(sys.argv[-1])\n"
            "path.write_text(path.read_text().replace('gain: 1.0', 'gain: 3.5'))\n"
        )
        nano.chmod(0o700)
        tui(path, b"q", target_editor=nano)
        tui(path, b"\x03", choose=True)
        wildcard = Path(directory) / "shared.yaml"
        wildcard.write_text(
            "/**:\n  ros__parameters:\n    gain: 2.0\n"
            "/test/*:\n  ros__parameters:\n    gain: 3.5\n"
        )
        wildcard_nano = Path(directory) / "wildcard-editor" / "nano"
        wildcard_nano.parent.mkdir()
        wildcard_nano.write_text(
            "#!/usr/bin/env python3\n"
            "import sys, termios\n"
            "from pathlib import Path\n"
            "assert termios.tcgetattr(0)[3] & termios.ICANON\n"
            "assert termios.tcgetattr(0)[3] & termios.ECHO\n"
            f"assert sys.argv[-1] == {str(wildcard)!r}\n"
            "if len(sys.argv) == 2:\n"
            "    sys.exit(0)\n"
            "assert sys.argv[1] == '+6,11' and len(sys.argv) == 3\n"
            "path = Path(sys.argv[-1])\n"
            "path.write_text(path.read_text().replace('gain: 3.5', 'gain: 4.5'))\n"
        )
        wildcard_nano.chmod(0o700)
        tui(wildcard, b"q", effective_start=True, target_editor=wildcard_nano)
        tui(path, b"q", wildcard=wildcard)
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
