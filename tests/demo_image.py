"""Exercise the actual image's demo command through a PTY, both directions."""
import errno
import fcntl
import os
import pty
import select
import shutil
import struct
import subprocess
import termios
import time

from tui_write import Screen


def demo(direction):
    master, slave = pty.openpty()
    screen = Screen(110, 26)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 110, 0, 0))
    initial = termios.tcgetattr(slave)
    child = subprocess.Popen(
        ["/usr/local/bin/anbai-demo"], stdin=slave, stdout=slave, stderr=slave,
        env={**os.environ, "TERM": "xterm-256color"},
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

    def wait(*tokens, raw=False, alternatives=()):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            pump()
            visible = transcript if raw else " ".join(screen.active_text().split()).encode()
            if all(token in visible for token in tokens):
                return 0
            for i, alternative in enumerate(alternatives, 1):
                if all(token in visible for token in alternative):
                    return i
            if child.poll() is not None and not select.select([master], [], [], 0)[0]:
                break
        raise AssertionError(f"{direction}: missing {tokens!r}: {screen.text()}\n{transcript[-3000:]!r}")

    try:
        wait(b"All parameters", b"a: apply", b"s: save", b"gain", b"label")
        wait(b"retry_count")
        if direction == "apply":
            os.write(master, b"2")
            wait("[2]─Nodes".encode(), b"Space: select")
            os.write(master, b"as")
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 6, 40, 0, 0))
            screen.resize(40, 6)
            wait("[2]─Nodes".encode(), b"Space: select")
            assert "CONFIRM" not in screen.text(), screen.text()
            os.write(master, b"3")
            wait(b"/anbai_demo/controller", b"a: apply", b"s: save")
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 110, 0, 0))
            screen.resize(110, 26)
            wait(b"All parameters", b"retry_count", b"a: apply")
        row = next(row.split() for row in screen.text().splitlines() if "retry_count" in row)
        assert row.index("retry_count") > 0 and row[row.index("retry_count") - 1] == "=", row
        # The first two sorted rows contain a long name/string and an array.
        # The normal demo can inspect both without changing its write plan.
        os.write(master, b"\r")
        wait(b"Details (node only)", b"calibration.velocity_feedforward.reference_description",
             b"Effective YAML (string)", b"Live ROS (string)", b"before applying new gains.")
        os.write(master, b"\r")
        wait(b"All parameters", b"a: apply")
        os.write(master, b"j")
        os.write(master, b"\r")
        wait(b"Details (node only)", b"calibration.velocity_samples",
             b"Effective YAML (integer_array)", b"Live ROS (integer_array)", b"1016]")
        os.write(master, b"\r")
        wait(b"All parameters", b"a: apply")
        # Exercise the bundled editor itself, without modifying the fixture.
        if direction == "apply":
            os.write(master, b"e")
            wait(b"GNU nano", raw=True)
            os.write(master, b"\x18")  # Ctrl-X, exit without editing.
            wait(b"All parameters", b"a: apply", b"Editor closed")
        # Switch to the sibling node, apply only its own YAML parameters,
        # and return to the controller without carrying its snapshot or plan.
        if direction == "apply":
            os.write(master, b"2")
            wait("[2]─Nodes".encode(), b"/anbai_demo/controller", b"/anbai_demo/drive", b"Space: select")
            # Mouse click highlights the sibling node without changing the target.
            row = next(i for i, line in enumerate(screen.text().splitlines())
                       if "/anbai_demo/drive" in line)
            column = screen.text().splitlines()[row].index("/anbai_demo/drive")
            # xterm SGR mouse protocol uses one-based coordinates.
            os.write(master, f"\x1b[<0;{column + 1};{row + 1}M".encode())
            wait(b"> /anbai_demo/drive", b"gain", b"Space: select")
            assert "wheel_radius" not in screen.text(), screen.text()
            os.write(master, b" ")
            wait(b"All parameters", b"wheel_radius", b"0.08", b"0.09", b"a: apply")
            wait(b"gain", b"0.75")
            assert "label" not in screen.text(), screen.text()
            # Leave the node panel after moving its cursor; stay on drive.
            os.write(master, b"2")
            wait("[2]─Nodes".encode(), b"/anbai_demo/controller", b"/anbai_demo/drive", b"Space: select")
            os.write(master, b"k")
            os.write(master, b"\x1b")
            wait(b"All parameters", b"wheel_radius", b"a: apply")
            os.write(master, b"a")
            wait(b"CONFIRM Apply: Effective YAML -> Live ROS (1)", b"wheel_radius", b"/anbai_demo/drive")
            os.write(master, b"y")
            wait(b"applied 1 parameter(s)")
            wait(b"a: apply", b"s: save")
            os.write(master, b"2")
            wait("[2]─Nodes".encode(), b"/anbai_demo/controller", b"/anbai_demo/drive", b"Space: select")
            os.write(master, b"k ")
            wait(b"All parameters", b"gain", b"1.25", b"a: apply")
            assert "wheel_radius" not in screen.text(), screen.text()
        # Both write directions must be scoped to the explicitly selected file/node.
        os.write(master, b"1")
        wait("[1]─Files".encode(), b"robot.yaml", b"sensors.yaml", b"Space: select")
        os.write(master, b"j ")
        wait(b"scan_rate", b"8.0", b"10.0", b"a: apply")
        assert "label" not in screen.text() and "wheel_radius" not in screen.text(), screen.text()
        os.write(master, b"a" if direction == "apply" else b"s")
        wait(b"CONFIRM", b"1 parameter(s)", b"scan_rate", b"/anbai_demo/sensors", b"sensors.yaml")
        os.write(master, b"y")
        wait(b"applied 1 parameter(s)" if direction == "apply" else b"saved 1 parameter(s)")
        wait(b"a: apply", b"s: save")
        os.write(master, b"1")
        wait("[1]─Files".encode(), b"robot.yaml", b"sensors.yaml", b"Space: select")
        os.write(master, b"k ")
        wait("[2]─Nodes".encode(), b"/anbai_demo/controller", b"/anbai_demo/drive",
             b"/anbai_demo/sensors", b"gain", b"1.5", b"Space: select")
        os.write(master, b"kk ")
        wait(b"gain", b"1.25", b"a: apply")
        os.write(master, b"a" if direction == "apply" else b"s")
        if direction == "apply":
            wait(b"CONFIRM Apply: Effective YAML -> Live ROS (3)", b"Before", b"After",
                 b"No YAML changes; other nodes unchanged.")
            os.write(master, b"y")
            wait(b"applied 3 parameter(s)")
        else:
            # Lowercase s excludes the shared gain. Cancel this review and
            # explicitly use the bulk operation for all three differences.
            wait(b"CONFIRM Save: Effective YAML <- Live ROS (2)",
                 b"Skipped shared parameters (1)", b"/anbai_demo/*: gain",
                 "enabled: true → false".encode(), 'label: "file" → "node"'.encode())
            os.write(master, b"n")
            wait(b"All parameters", b"S: save all")
            for _ in range(3):
                os.write(master, b"S")
                wait(b"CONFIRM Shared Save", b"Live ROS (3)",
                     b"/anbai_demo/* [shared]", "gain: 1.0 → 1.25".encode(),
                     "enabled: true → false".encode(), 'label: "file" → "node"'.encode(),
                     b"Affected (2):", b"/anbai_demo/controller", b"/anbai_demo/sensors",
                     b"Overridden (1): /anbai_demo/drive")
                os.write(master, b"y")
                outcome = wait(b"saved shared definitions",
                               alternatives=((b"visible graph changed", b"file not", b"r: refresh"),))
                if outcome == 0:
                    break
                # Only re-review an explicitly rejected graph change in this
                # disposable test, never retry an unknown write.
                os.write(master, b"r")
                wait(b"All parameters", b"S: save all")
            else:
                raise AssertionError("Demo bulk Shared Save never obtained a stable graph")
        os.write(master, b"q")
        wait(b"=== Final demo YAML (disposable) ===", raw=True)
        assert child.wait(timeout=5) == 0
        # Read the rest of the terminal output after exit.
        pump()
        assert termios.tcgetattr(slave) == initial
        assert b"\x1b[?1006h" in transcript and b"\x1b[?1006l" in transcript
        final = bytes(transcript).split(b"=== Final demo YAML (disposable) ===", 1)[1]
        assert b"# example gain" in final
        assert b"retry_count: 3 # same as live" in final
        assert b"wheel_radius: 0.09" in final
        assert b"/anbai_demo/*:" in final and b"gain: 0.75 # exact override" in final
        assert b"=== Final sensors YAML (disposable) ===" in final
        assert (b"scan_rate: 10.0" if direction == "apply" else b"scan_rate: 8.0") in final
        if direction == "apply":
            assert b'gain: 1.0' in final and b'enabled: true' in final and b'label: "file"' in final
        else:
            assert b'gain: 1.25' in final and b'enabled: false' in final and b'label: "node"' in final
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
    assert os.environ.get("EDITOR") == "nano"
    assert shutil.which("nano"), "the demo must provide its default editor"
    demo("apply")
    demo("save")
    print("ANBAI_DEMO_IMAGE_PASS")
