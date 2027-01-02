"""Exercise explicit TUI writes in a PTY with disposable files and ROS nodes."""
import codecs
import errno
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import shlex
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

TARGET = "/apply_test/target"
SLOW = "/apply_test/slow"


def cli(*args):
    result = subprocess.run(["/anbai", *map(str, args)], capture_output=True,
                            text=True, timeout=20)
    assert result.returncode == 0, result
    return result.stdout


class Screen:
    """Small VT100 subset for reconstructing Ratatui's actual diff-rendered screen."""
    CSI = re.compile(r"\x1b\[([0-?]*)([ -/]*)([@-~])")

    def __init__(self, cols, rows):
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.pending = ""
        self.primary = None
        self.resize(cols, rows)

    def resize(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.cells = [[" "] * cols for _ in range(rows)]
        self.x = self.y = 0
        if self.primary is not None:
            self.primary = ([[" "] * cols for _ in range(rows)], 0, 0)

    def feed(self, data):
        self.pending += self.decoder.decode(data)
        i = 0
        while i < len(self.pending):
            char = self.pending[i]
            if char == "\x1b":
                if i + 1 == len(self.pending):
                    break
                if self.pending[i + 1] == "[":
                    match = self.CSI.match(self.pending, i)
                    if match is None:
                        break
                    params, _, command = match.groups()
                    if command in ("H", "f"):
                        values = (params.split(";") + ["1", "1"])[:2]
                        self.y = min(self.rows - 1, max(0, int(values[0] or "1") - 1))
                        self.x = min(self.cols - 1, max(0, int(values[1] or "1") - 1))
                    elif command == "J" and params in ("2", "3"):
                        self.cells = [[" "] * self.cols for _ in range(self.rows)]
                    elif command == "K":
                        if params == "2":
                            self.cells[self.y] = [" "] * self.cols
                        else:
                            self.cells[self.y][self.x:] = [" "] * (self.cols - self.x)
                    elif command in ("A", "B", "C", "D"):
                        count = int(params or "1")
                        if command == "A":
                            self.y = max(0, self.y - count)
                        elif command == "B":
                            self.y = min(self.rows - 1, self.y + count)
                        elif command == "C":
                            self.x = min(self.cols - 1, self.x + count)
                        else:
                            self.x = max(0, self.x - count)
                    elif params == "?1049" and command == "h":
                        # xterm alternate-screen entry saves the primary screen
                        # and starts with a cleared alternate buffer. Each new
                        # Ratatui session must not inherit the previous table.
                        if self.primary is None:
                            self.primary = (self.cells, self.x, self.y)
                        self.cells = [[" "] * self.cols for _ in range(self.rows)]
                        self.x = self.y = 0
                    elif params == "?1049" and command == "l":
                        if self.primary is not None:
                            self.cells, self.x, self.y = self.primary
                            self.primary = None
                    # Ignore SGR, other cursor modes, and DSR.
                    i = match.end()
                    continue
                i += 2
                continue
            if char == "\r":
                self.x = 0
            elif char == "\n":
                self.y = min(self.rows - 1, self.y + 1)
            elif char == "\b":
                self.x = max(0, self.x - 1)
            elif char >= " ":
                if self.x < self.cols:
                    self.cells[self.y][self.x] = char
                    self.x += 1
            i += 1
        self.pending = self.pending[i:]

    def text(self):
        return "\n".join("".join(row) for row in self.cells)

    def active_text(self):
        # A modal paints over the previous view. Assertions about the plan
        # should inspect the dialog itself, not passive background values.
        lines = self.text().splitlines()
        for top, line in enumerate(lines):
            for title in ("╭─CONFIRM", "╭─No changes", "╭─Shell command"):
                left = line.find(title)
                if left < 0:
                    continue
                right = line.find("╮", left)
                if right >= 0:
                    for bottom in range(top + 1, len(lines)):
                        if lines[bottom][left] == "╰" and lines[bottom][right] == "╯":
                            return "\n".join(row[left:right + 1] for row in lines[top:bottom + 1])
                # PTY reads can split a single redraw before the bottom
                # border arrives. Do not match passive background content
                # as if it were the completed confirmation.
                return ""
        return self.text()


class Terminal:
    def __init__(self, path, target, effective=False):
        self.effective = effective
        self.master, self.slave = pty.openpty()
        self.screen = Screen(110, 26)
        self.resize(110, 26)
        self.initial = termios.tcgetattr(self.slave)
        self.process = subprocess.Popen(
            ["/anbai", "tui", str(path), target], stdin=self.slave,
            stdout=self.slave, stderr=self.slave,
            env={**os.environ, "TERM": "xterm-256color", "SHELL": "/bin/sh"},
        )
        self.transcript = bytearray()
        self.answered = 0

    def resize(self, cols, rows):
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        # Ratatui emits only changed cells when the terminal size is unchanged.
        # Clearing the reconstruction here would lose cells the real terminal retains.
        if (cols, rows) != (self.screen.cols, self.screen.rows):
            self.screen.resize(cols, rows)

    def contains(self, tokens):
        screen = " ".join(self.screen.active_text().split()).encode()
        return bool(self.transcript) and all(
            token in self.transcript if token.startswith(b"\x1b") else token in screen
            for token in tokens
        )

    def wait(self, *tokens, alternatives=()):
        groups = (tokens, *alternatives)
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            for index, group in enumerate(groups):
                if self.contains(group):
                    return index
            if select.select([self.master], [], [], 0.1)[0]:
                try:
                    data = os.read(self.master, 8192)
                    self.transcript.extend(data)
                    self.screen.feed(data)
                    queries = self.transcript.count(b"\x1b[6n")
                    while self.answered < queries:
                        os.write(self.master, b"\x1b[1;1R")
                        self.answered += 1
                except OSError as exc:
                    if exc.errno == errno.EIO:
                        break
                    raise
            for index, group in enumerate(groups):
                if self.contains(group):
                    return index
        raise AssertionError(f"Missing {groups!r}; screen:\n{self.screen.text()}\ninput tail: {self.transcript[-3000:]!r}")

    def press(self, key):
        self.transcript.clear()
        self.answered = 0
        os.write(self.master, key)

    def refresh(self):
        self.press(b"r")
        self.wait(b"Refreshing")
        self.wait(b"a: apply", b"s: save")
        assert b"\x1b[2J" not in self.transcript, "refresh cleared the whole screen"

    def prepare(self, direction):
        self.press(b"a" if direction == "apply" else b"s")
        if direction == "apply":
            self.wait(b"CONFIRM", b"Apply:", b"Before", b"After",
                      b"confirm write", b"File YAML -> Live ROS")
        else:
            self.wait(b"CONFIRM", b"Save:", "→".encode(),
                      b"YAML only; no live ROS writes.", b"confirm write", b"File YAML <- Live ROS")

    def __enter__(self):
        try:
            self.wait(b"All parameters", b"a: apply",
                      b"Node only" if self.effective else b"s: save")
            return self
        except BaseException:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait()
            os.close(self.master)
            os.close(self.slave)
            raise

    def __exit__(self, *_):
        try:
            if self.process.poll() is None:
                self.press(b"q")
                self.wait(b"\x1b[?1049l")
                assert self.process.wait(timeout=5) == 0
                assert termios.tcgetattr(self.slave) == self.initial
        finally:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait()
            os.close(self.master)
            os.close(self.slave)


def test(directory):
    path = directory / "robot.yaml"
    source = (f"{TARGET}:\n  ros__parameters:\n"
              '    gain: 2.0 # keep comment\n    label: "new"\n'
              '    commands: ["old"]\n').encode()
    path.write_bytes(source)
    before = cli("fetch", TARGET)
    with Terminal(path, TARGET) as term:
        # The shell prompt executes only the entered command after explicit
        # Enter, with the real terminal restored, then refreshes the target.
        marker = directory / "shell-marker"
        command = f"printf ok > {shlex.quote(str(marker))}; printf SHELL_TEST_OK; exit 7"
        term.press(b":")
        term.wait(b"Shell command", b"Enter: run")
        term.press(command.encode())
        term.wait(b"SHELL_TEST_OK")
        assert not marker.exists()
        term.press(b"\x1b")
        term.wait(b"a: apply", b"s: save")
        assert not marker.exists()
        term.press(b":")
        term.wait(b"Shell command")
        # A bracketed paste with a newline is rejected in its entirety.
        term.press(b"\x1b[200~echo unsafe\nexit\x1b[201~")
        term.press(b"\r")
        term.wait(b"a: apply", b"s: save")
        assert not marker.exists()
        term.press(b":")
        term.wait(b"Shell command")
        term.press(command.encode())
        term.wait(b"SHELL_TEST_OK")
        term.press(b"\r")
        term.wait(b"Press Enter to return to anbai...")
        assert marker.read_text() == "ok"
        assert termios.tcgetattr(term.slave) == term.initial
        assert b"\x1b[?1049l" in term.transcript
        term.press(b"\r")
        term.wait(b"Shell command: exit status: 7", b"a: apply", b"s: save")
        marker.unlink()
        assert cli("fetch", TARGET) == before

        # Filter/selection does not narrow the whole-file plan.
        term.press(b"d")
        term.wait(b"Differences only")
        # Enter queued before the preview is displayed cannot confirm it.
        term.press(b"a\r")
        term.wait(b"CONFIRM", b"Apply:", b"2 parameter(s)", b"gain", b"label")
        assert "Differences only" in term.screen.text(), term.screen.text()
        assert "Differences only" not in term.screen.active_text(), term.screen.active_text()
        assert cli("fetch", TARGET) == before
        # The preview is readable in a low VS Code terminal; true tiny
        # viewports still disable confirmation.
        term.resize(40, 5)
        term.wait(b"CONFIRM", b"Apply:", b"Enter/y:write")
        term.press(b"j")
        term.press(b"k")
        term.resize(40, 4)
        term.wait(b"terminal too small")
        term.press(b"\r")
        assert cli("fetch", TARGET) == before
        term.resize(28, 7)
        term.wait(b"terminal too small")
        term.press(b"y")
        assert cli("fetch", TARGET) == before
        term.resize(40, 5)
        term.wait(b"CONFIRM", b"Apply:", b"Enter/y:write")
        term.resize(110, 26)
        term.wait(b"CONFIRM", b"Apply:")
        term.press(b"n")
        term.wait(b"a: apply", b"s: save")
        assert path.read_bytes() == source

        # Source changed since the actual frozen preview: do not send.
        term.prepare("apply")
        stale = source + b"# external edit\n"
        path.write_bytes(stale)
        term.press(b"y")
        term.wait(b"YAML source changed", b"no update sent")
        assert cli("fetch", TARGET) == before
        assert path.read_bytes() == stale
        path.write_bytes(source)
        term.refresh()

        # The ROS state changed after preview: refusal, not a silent replan.
        term.prepare("apply")
        external = directory / "external.yaml"
        external.write_bytes(source.replace(b"gain: 2.0", b"gain: 1.5"))
        assert "applied 2 parameter(s)" in cli("apply", external, TARGET, "-y")
        changed = cli("fetch", TARGET)
        term.press(b"y")
        term.wait(b"changed during preflight", b"no update sent")
        assert cli("fetch", TARGET) == changed
        assert path.read_bytes() == source
        term.refresh()

        # A deliberate y sends exactly one atomic request, file unchanged.
        term.prepare("apply")
        term.press(b"yy")
        term.wait(b"applied 1 parameter(s)", b"verified")
        assert "gain" not in term.screen.text() and "label" not in term.screen.text(), term.screen.text()
        applied = cli("fetch", TARGET)
        assert '"gain"\tdouble\t2.0' in applied and '"label"\tstring\t"new"' in applied
        assert '"untouched"\tinteger\t42' in applied
        assert path.read_bytes() == source
        term.wait(b"a: apply", b"s: save")
        assert "gain" not in term.screen.text() and "label" not in term.screen.text(), term.screen.text()
        term.press(b"a")
        term.wait(b"No changes", b"no write")

        # Save existing scalar changes without touching live values.
        external.write_bytes(source.replace(b"gain: 2.0", b"gain: 3.0").replace(b'"new"', b'"other"'))
        assert "applied 2 parameter(s)" in cli("apply", external, TARGET, "-y")
        live = cli("fetch", TARGET)
        term.refresh()
        term.prepare("save")
        term.wait(b"2 parameter(s)", b"gain", b"label")
        term.press(b"n")
        term.wait(b"a: apply", b"s: save")
        assert path.read_bytes() == source and cli("fetch", TARGET) == live
        term.prepare("save")
        path.write_bytes(stale)
        term.press(b"y")
        term.wait(b"YAML source changed since preview", b"file not saved")
        assert path.read_bytes() == stale and cli("fetch", TARGET) == live
        path.write_bytes(source)
        term.refresh()
        term.prepare("save")
        term.press(b"\r\r")
        term.wait(b"saved 2 parameter(s)")
        assert "gain" not in term.screen.text() and "label" not in term.screen.text(), term.screen.text()
        golden = external.read_bytes()
        assert path.read_bytes() == golden
        assert cli("fetch", TARGET) == live
        term.wait(b"a: apply", b"s: save")
        assert "gain" not in term.screen.text() and "label" not in term.screen.text(), term.screen.text()
        term.press(b"s")
        term.wait(b"No changes", b"no write")
        assert path.read_bytes() == golden

        # Existing array elements can be saved with the same confirmation flow.
        array_change = golden.replace(b'commands: ["old"]', b'commands: ["new"]')
        path.write_bytes(array_change)
        term.refresh()
        term.prepare("save")
        term.wait(b"1 parameter(s)", b"commands")
        term.press(b"y")
        term.wait(b"saved 1 parameter(s)")
        term.wait(b"a: apply", b"s: save")
        assert path.read_bytes() == golden and cli("fetch", TARGET) == live

        # A length change uses the same confirmation flow and warns about item comments.
        resized = golden.replace(b'commands: ["old"]', b'commands: ["old", "extra"]')
        path.write_bytes(resized)
        term.refresh()
        term.prepare("save")
        term.wait(b"1 parameter(s)", b"commands",
                  b"Warning: Array resizing may remove item comments")
        term.press(b"y")
        term.wait(b"saved 1 parameter(s)")
        term.wait(b"a: apply", b"s: save")
        assert path.read_bytes() == golden and cli("fetch", TARGET) == live

        # A rejected atomic request is reported rather than retried.
        rejected = golden.replace(b"gain: 3.0", b"gain: 11.0")
        path.write_bytes(rejected)
        term.refresh()
        term.prepare("apply")
        term.press(b"y")
        term.wait(b"atomic update rejected", b"gain too high")
        assert path.read_bytes() == rejected and cli("fetch", TARGET) == live

        # Explicit detail scope works even if unrelated file names cannot sync.
        scoped = golden.replace(b"gain: 3.0", b"gain: 2.0").replace(b'"other"', b'"pending"')
        scoped += b'    file_only: 12\n    untouched: "wrong type"\n'
        path.write_bytes(scoped)
        term.refresh()
        term.press(b"/gain\r")
        term.wait(b"Find: /gain", b"a: apply")
        term.press(b"\r")
        term.wait(b"Parameter details", b"gain", b"a: apply this", b"s: save this")
        term.press(b"a\r")
        term.wait(b"CONFIRM", b"Apply:", b"1 parameter(s)", b'Scope: parameter "gain" only')
        assert b'"label"' not in term.screen.active_text().encode()
        assert cli("fetch", TARGET) == live and path.read_bytes() == scoped
        term.press(b"y")
        term.wait(b"applied 1 parameter(s)", b"verified 1 file parameter(s)")
        term.wait(b"a: apply", b"s: save")
        applied = cli("fetch", TARGET)
        assert applied == live.replace('"gain"\tdouble\t3.0', '"gain"\tdouble\t2.0')
        assert applied != live and path.read_bytes() == scoped

        term.press(b"/\x15label\r")
        term.wait(b"Find: /label", b"a: apply")
        term.press(b"\r")
        term.wait(b"Parameter details", b"label", b"a: apply this", b"s: save this")
        term.prepare("save")
        term.wait(b"1 parameter(s)", 'label: "pending" → "other"'.encode())
        assert "gain:" not in term.screen.active_text()
        term.press(b"y")
        term.wait(b"saved 1 parameter(s)")
        term.wait(b"a: apply", b"s: save")
        assert path.read_bytes() == scoped.replace(b'"pending"', b'"other"')
        assert cli("fetch", TARGET) == applied

        # Returning to the list restores all-file scope and its strict rejection.
        term.press(b"a")
        term.wait(b"Plan rejected", b"no write", b"file_only")
        assert cli("fetch", TARGET) == applied

    # A timeout is not cancellation or success, and there is no retry.
    slow = directory / "slow.yaml"
    slow.write_text(f"{SLOW}:\n  ros__parameters:\n    gain: 2\n")
    with Terminal(slow, SLOW) as term:
        term.prepare("apply")
        term.press(b"y")
        term.wait(b"Write in progress")
        term.press(b"q")
        term.wait(b"write outcome unknown")
        assert term.process.poll() is None, "in-flight quit falsely cancelled the write"
        term.press(b"a")  # Must refresh before a new attempt.
        time.sleep(4)
        assert '"gain"\tinteger\t2' in cli("fetch", SLOW)
        assert slow.read_text() == f"{SLOW}:\n  ros__parameters:\n    gain: 2\n"
    assert sorted(p.name for p in directory.iterdir()) == ["external.yaml", "robot.yaml", "slow.yaml"]


def test_wildcard(directory):
    path = directory / "wildcard.yaml"
    sibling = "/apply_test/sibling"
    sibling_before = cli("fetch", sibling)
    before = cli("fetch", TARGET)
    shared = (b"/apply_test/*:\n  ros__parameters:\n    gain: 4.0\n"
              b'    label: "shared"\n'
              + f"{TARGET}:\n  ros__parameters:\n    gain: 5.0\n".encode())
    path.write_bytes(shared)

    def refresh(term):
        term.press(b"r")
        term.wait(b"Refreshing")
        term.wait(b"Node only", b"Effective YAML", b"a: apply")

    def preview(term, *extra):
        term.press(b"a")
        term.wait(b"CONFIRM Apply: Effective YAML -> Live ROS",
                  b"selected live node: /apply_test/target",
                  b"No YAML changes; other nodes unchanged.", *extra)

    with Terminal(path, TARGET, effective=True) as term:
        # Effective-mode help explains editor jumps to the winning definition.
        term.press(b"?")
        term.wait(b"Effective YAML: node only", b"Edit YAML")
        term.press(b"?")
        term.wait(b"Node only", b"a: apply")
        preview(term, b"Scope: all effective parameters for this node only",
                b"gain", b"label", b"5.0")
        term.press(b"n")
        term.wait(b"Node only", b"a: apply")
        assert cli("fetch", TARGET) == before

        # Changed mode before preflight blocks both directions until refresh.
        exact = f"{TARGET}:\n  ros__parameters:\n    gain: 5.0\n".encode()
        path.write_bytes(exact)
        term.press(b"a")
        term.wait(b"Plan rejected", b"YAML mode changed")
        assert cli("fetch", TARGET) == before
        path.write_bytes(shared)
        refresh(term)

        # Any source byte change after preview rejects the frozen plan.
        preview(term)
        path.write_bytes(shared + b"# changed\n")
        term.press(b"y")
        term.wait(b"YAML source changed", b"no update sent")
        assert cli("fetch", TARGET) == before
        path.write_bytes(shared)
        refresh(term)

        # Only the exact override wins for gain, without applying shared label.
        term.press(b"/gain\r")
        term.wait(b"Find: /gain")
        term.press(b"\r")
        term.wait(b"Details (node only)", b"a: apply this", b"gain",
                  b"Defined by: /apply_test/target")
        preview(term, b'Scope: parameter "gain" only', b"5.0")
        term.press(b"y")
        term.wait(b"applied 1 parameter(s)", b"verified 1 file parameter(s)")
        term.wait(b"Node only", b"a: apply")
        applied = cli("fetch", TARGET)
        assert applied == before.replace('"gain"\tdouble\t1.0', '"gain"\tdouble\t5.0')
        assert applied != before
        assert cli("fetch", sibling) == sibling_before and path.read_bytes() == shared

        # The list Apply remains all effective parameters despite Find.
        preview(term, b"Scope: all effective parameters for this node only", b"label")
        term.press(b"y")
        term.wait(b"applied 1 parameter(s)", b"verified 2 file parameter(s)")
        term.wait(b"Node only", b"a: apply")
        applied = cli("fetch", TARGET)
        assert '"label"\tstring\t"shared"' in applied
        assert '"gain"\tdouble\t5.0' in applied
        assert cli("fetch", sibling) == sibling_before and path.read_bytes() == shared

        # A changed live value inside the frozen scope refuses execution.
        changed_source = shared.replace(b"gain: 5.0", b"gain: 7.0")
        path.write_bytes(changed_source)
        refresh(term)
        preview(term)
        external = directory / "wildcard-live-change.yaml"
        external.write_bytes(exact.replace(b"gain: 5.0", b"gain: 6.0"))
        cli("apply", external, TARGET, "-y")
        changed = cli("fetch", TARGET)
        term.press(b"y")
        term.wait(b"changed during preflight", b"no update sent")
        assert cli("fetch", TARGET) == changed
        assert path.read_bytes() == changed_source

        # Atomic rejection cannot modify the shared label either.
        rejected = shared.replace(b"gain: 5.0", b"gain: 11.0").replace(b'"shared"', b'"reject"')
        path.write_bytes(rejected)
        refresh(term)
        preview(term, b"11.0", b"label")
        term.press(b"y")
        term.wait(b"atomic update rejected", b"gain too high")
        assert cli("fetch", TARGET) == changed
        assert cli("fetch", sibling) == sibling_before and path.read_bytes() == rejected

        # Exact snapshot becoming wildcard before a write must also fail closed.
        path.write_bytes(exact)
        term.press(b"r")
        term.wait(b"Refreshing")
        term.wait(b"a: apply", b"s: save")
        path.write_bytes(shared)
        term.press(b"s")
        term.wait(b"Plan rejected", b"YAML mode changed")
        assert cli("fetch", TARGET) == changed
        assert cli("fetch", sibling) == sibling_before and path.read_bytes() == shared


def test_wildcard_save(directory):
    path = directory / "shared.yaml"
    external = directory / "live.yaml"
    sibling = "/apply_test/sibling"
    shared = (b"/apply_test/*:\n  ros__parameters:\n"
              b"    gain: 4.0 # shared comment\n"
              b'    label: "shared"\n')
    path.write_bytes(shared)
    sibling_before = cli("fetch", sibling)
    sibling_comparison = cli("compare", path, sibling)
    before = cli("fetch", TARGET)

    def refresh(term):
        term.press(b"r")
        term.wait(b"Refreshing")
        term.wait(b"Node only", b"Effective YAML", b"s: save")

    def preview(term, *extra):
        term.press(b"s")
        term.wait(b"CONFIRM Save: Effective YAML <- Live ROS",
                  b"Node: /apply_test/target",
                  b"YAML only; no live ROS writes.", *extra)
        assert "Affected" not in term.screen.active_text()
        assert "Defined by:" not in term.screen.active_text()

    def change_gain(gain):
        external.write_text(f"{TARGET}:\n  ros__parameters:\n    gain: {gain}.0\n")
        cli("apply", external, TARGET, "-y")

    with Terminal(path, TARGET, effective=True) as term:
        # No exact selector exists. Ordinary Save must not create one.
        term.press(b"s")
        term.wait(b"No changes; shared parameters skipped", b"Skipped shared parameters (2)")
        term.press(b"y")
        assert path.read_bytes() == shared
        term.press(b"n")
        term.wait(b"Node only", b"s: save")
        assert path.read_bytes() == shared and cli("fetch", TARGET) == before

        # Bulk Save applies exact gain, explicitly skipping the differing shared label.
        partial = shared + (f"{TARGET}:\n  ros__parameters:\n"
                            '    gain: 4.0 # exact\n').encode()
        path.write_bytes(partial)
        refresh(term)
        preview(term, b"Skipped shared parameters (1)", b"/apply_test/*: label", "gain: 4.0 → 1.0".encode())
        term.press(b"y")
        term.wait(b"saved 1 parameter(s)")
        term.wait(b"Node only", b"s: save")
        assert path.read_bytes() == partial.replace(b"gain: 4.0 # exact", b"gain: 1.0 # exact")
        assert cli("fetch", TARGET) == before
        assert cli("compare", path, sibling) == sibling_comparison

        # Provide existing exact definitions for both changed parameters.
        source = partial + b'    label: "shared" # exact\n'
        path.write_bytes(source)
        refresh(term)
        preview(term, b"Live ROS (2)", "gain: 4.0 → 1.0".encode(),
                'label: "shared" → "old"'.encode())
        screen = term.screen.active_text()
        assert "[shared]" not in screen and "[exact]" not in screen
        assert "Skipped shared parameters" not in screen
        assert screen.count("/apply_test/target") == 1
        term.press(b"n")
        term.wait(b"Node only", b"s: save")
        assert path.read_bytes() == source and cli("fetch", TARGET) == before

        # A changed source, even a comment, invalidates the frozen candidate.
        preview(term)
        stale = source + b"# external comment\n"
        path.write_bytes(stale)
        term.press(b"y")
        term.wait(b"YAML source changed", b"file not saved")
        assert path.read_bytes() == stale and cli("fetch", TARGET) == before
        path.write_bytes(source)
        refresh(term)

        # A changed ROS value must not be silently saved from stale preview.
        preview(term)
        change_gain(2)
        live = cli("fetch", TARGET)
        term.press(b"y")
        term.wait(b"changed during preflight", b"file not saved")
        assert path.read_bytes() == source and cli("fetch", TARGET) == live
        refresh(term)

        preview(term, "gain: 4.0 → 2.0".encode())
        term.press(b"y")
        term.wait(b"saved 2 parameter(s)")
        term.wait(b"Node only", b"s: save")
        expected = source.replace(b"gain: 4.0 # exact", b"gain: 2.0 # exact").replace(
            b'label: "shared" # exact', b'label: "old" # exact'
        )
        assert path.read_bytes() == expected
        assert cli("fetch", TARGET) == live
        assert cli("fetch", sibling) == sibling_before
        assert cli("compare", path, sibling) == sibling_comparison

        # A later winning exact value is edited in place, preserving the
        # existing shared section, comments, and other exact parameters.
        change_gain(3)
        live = cli("fetch", TARGET)
        refresh(term)
        term.press(b"/gain\r")
        term.wait(b"Find: /gain")
        term.press(b"\r")
        term.wait(b"Details (node only)", b"s: save this",
                  b"Defined by: /apply_test/target")
        preview(term, b"Live ROS (1)", "gain: 2.0 → 3.0".encode())
        screen = term.screen.active_text()
        assert "label:" not in screen
        assert "[shared]" not in screen and "[exact]" not in screen
        assert screen.count("/apply_test/target") == 1
        term.press(b"y")
        term.wait(b"saved 1 parameter(s)")
        term.wait(b"Node only", b"s: save")
        expected = expected.replace(b"gain: 2.0 # exact", b"gain: 3.0 # exact")
        assert path.read_bytes() == expected and cli("fetch", TARGET) == live
        assert cli("compare", path, sibling) == sibling_comparison

        # Existing exact selector shadowed by a later wildcard: do not
        # duplicate, reorder or edit the shared source.
        shadowed = (f"{TARGET}:\n  ros__parameters:\n    gain: 1.0\n".encode()
                    + shared)
        path.write_bytes(shadowed)
        refresh(term)
        term.press(b"s")
        term.wait(b"No changes; shared parameters skipped", b"Skipped shared parameters (2)")
        term.press(b"n")
        term.wait(b"Node only", b"s: save")
        assert path.read_bytes() == shadowed and cli("fetch", TARGET) == live
        assert cli("fetch", sibling) == sibling_before


def test_shared_save(directory):
    path = directory / "shared.yaml"
    external = directory / "live.yaml"
    source = (b"/apply_test/*:\n  ros__parameters:\n"
              b"    gain: 4.0 # shared comment\n"
              b'    label: "shared"\n'
              b"/apply_test/sibling:\n  ros__parameters:\n    gain: 9.0\n")
    path.write_bytes(source)
    target_before = cli("fetch", TARGET)
    sibling_before = cli("fetch", "/apply_test/sibling")
    sibling_comparison = cli("compare", path, "/apply_test/sibling")

    def refresh(term):
        term.press(b"r")
        term.wait(b"Refreshing")
        term.wait(b"Node only", b"Effective YAML", b"s: save")

    def preview(term):
        term.press(b"/\x15gain\r")
        term.wait(b"Find: /gain")
        term.press(b"\r")
        term.wait(b"Details (node only)", b"s: save shared", b"Defined by: /apply_test/*")
        term.press(b"s")
        term.wait(b"CONFIRM Shared Save", b"/apply_test/* [shared]",
                  b"future matching nodes may be affected",
                  b"Affected (4):", b"/apply_test/target", b"/apply_test/slow",
                  b"Overridden (1): /apply_test/sibling", b"Unmatched: 1",
                  "gain: 4.0 →".encode(), b"confirm write")

    with Terminal(path, TARGET, effective=True) as term:
        preview(term)
        print("SHARED_SAVE_PREVIEW\n" + term.screen.text(), flush=True)
        term.resize(60, 8)
        term.wait(b"Scroll to end")
        term.press(b"y")
        assert path.read_bytes() == source
        term.press(b"\r")
        term.wait(b"Scroll to end")
        assert path.read_bytes() == source
        term.resize(110, 26)
        term.wait(b"Enter/y: confirm write")
        term.press(b"\x1b")
        term.wait(b"Details (node only)", b"s: save shared", b"Defined by: /apply_test/*")
        assert path.read_bytes() == source
        term.press(b"s")
        term.wait(b"CONFIRM Shared Save", b"confirm write")
        term.press(b"n")
        term.wait(b"Details (node only)", b"s: save shared")
        assert path.read_bytes() == source and cli("fetch", TARGET) == target_before
        term.press(b"\x1b")
        term.wait(b"Node only", b"a: apply")

        # A changed winning origin prevents shared preparation, keeps
        # the parameter details open, and allows a fresh Apply preview.
        term.press(b"/\x15gain\r")
        term.wait(b"Find: /gain")
        term.press(b"\r")
        term.wait(b"Details (node only)", b"Defined by: /apply_test/*")
        changed_origin = source + f"{TARGET}:\n  ros__parameters:\n    gain: 8.0\n".encode()
        path.write_bytes(changed_origin)
        term.press(b"s")
        term.wait(b"Details (node only)", b"Plan rejected", b"no write")
        term.press(b"a")
        term.wait(b"CONFIRM Apply", b'Scope: parameter "gain" only', b"8.0")
        term.press(b"n")
        term.wait(b"Details (node only)", b"gain")
        term.press(b"\x1b")
        term.wait(b"Node only", b"a: apply")
        assert path.read_bytes() == changed_origin and cli("fetch", TARGET) == target_before
        path.write_bytes(source)
        refresh(term)

        # Stale source, live input, and graph are independently refused.
        preview(term)
        stale = source + b"# external edit\n"
        path.write_bytes(stale)
        term.press(b"y")
        term.wait(b"YAML source changed", b"file not saved")
        assert path.read_bytes() == stale and cli("fetch", TARGET) == target_before
        path.write_bytes(source)
        refresh(term)

        preview(term)
        external.write_text(f"{TARGET}:\n  ros__parameters:\n    gain: 2.0\n")
        cli("apply", external, TARGET, "-y")
        live = cli("fetch", TARGET)
        term.press(b"y")
        term.wait(b"changed during preflight", b"file not")
        assert path.read_bytes() == source and cli("fetch", TARGET) == live
        refresh(term)

        # Real DDS discovery may transiently lose a fixture node. Such
        # a reviewed graph change must fail closed, not be bypassed by
        # production code. For the successful-write test only, explicitly
        # refresh and review a new plan (bounded to three attempts).
        for attempt in range(3):
            preview(term)
            term.wait("gain: 4.0 → 2.0".encode())
            term.press(b"\r")
            outcome = term.wait(
                b"saved shared definition",
                # The narrow comparison panel may wrap "file not saved"
                # across bordered rows; use independent visible tokens.
                alternatives=((b"visible graph changed", b"file not", b"r: refresh"),),
            )
            if outcome == 0:
                break
            assert path.read_bytes() == source and cli("fetch", TARGET) == live
            assert cli("fetch", "/apply_test/sibling") == sibling_before
            print(f"Graph changed before shared test commit; explicit fresh review {attempt + 1}", flush=True)
            refresh(term)
        else:
            raise AssertionError("Shared Save never obtained a stable reviewed graph")
        term.wait(b"Node only", b"a: apply")
        assert path.read_bytes() == source.replace(b"gain: 4.0", b"gain: 2.0")
        assert cli("fetch", TARGET) == live
        assert cli("fetch", "/apply_test/sibling") == sibling_before
        assert cli("compare", path, "/apply_test/sibling") == sibling_comparison

        # Restore the source only through the disposable fixture to exercise
        # graph drift independently after the successful shared commit.
        path.write_bytes(source)
        refresh(term)
        preview(term)
        extra = subprocess.Popen([sys.executable, "-u", "-c",
            "import rclpy; from rclpy.node import Node; rclpy.init(args=[]); "
            "n=Node('newcomer', namespace='/apply_test'); "
            "print('READY', flush=True); rclpy.spin(n)"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            assert select.select([extra.stdout], [], [], 10)[0]
            assert extra.stdout.readline().strip() == "READY"
            assert "/apply_test/newcomer" in cli("nodes")
            term.press(b"y")
            term.wait(b"visible graph changed", b"file not")
            assert path.read_bytes() == source and cli("fetch", TARGET) == live
        finally:
            extra.send_signal(signal.SIGINT)
            try:
                extra.wait(timeout=10)
            except subprocess.TimeoutExpired:
                extra.kill()
                extra.wait()

        # A later exact definition wins: uppercase S is not available.
        shadowed = (source + f"{TARGET}:\n  ros__parameters:\n    gain: 8.0\n".encode())
        path.write_bytes(shadowed)
        refresh(term)
        term.press(b"/\x15gain\r")
        term.wait(b"Find: /gain")
        term.press(b"\r")
        term.wait(b"Details (node only)", b"Defined by: /apply_test/target")
        assert "s: save shared" not in term.screen.text()
        term.press(b"S")
        term.wait(b"Details (node only)")
        assert path.read_bytes() == shadowed and cli("fetch", TARGET) == live
        term.press(b"\x1b")
        term.wait(b"Node only", b"a: apply")


def test_shared_bulk_save(directory):
    path = directory / "shared-bulk.yaml"
    external = directory / "bulk-live.yaml"
    source = (b"/apply_test/**:\n  ros__parameters:\n"
              b'    label: "shared" # global label\n'
              b'    commands: ["planned"]\n'
              b"/apply_test/*:\n  ros__parameters:\n"
              b"    gain: 4.0 # shared gain\n"
              b"/apply_test/sibling:\n  ros__parameters:\n    gain: 9.0\n"
              + f"{TARGET}:\n  ros__parameters:\n    untouched: 7\n".encode())
    path.write_bytes(source)
    sibling = "/apply_test/sibling"
    target_before, sibling_before = cli("fetch", TARGET), cli("fetch", sibling)

    def unchanged(original=source, live=target_before):
        assert path.read_bytes() == original
        assert cli("fetch", TARGET) == live
        assert cli("fetch", sibling) == sibling_before

    def preview(term):
        term.resize(150, 100)
        term.press(b"S")
        term.wait(b"CONFIRM Shared Save",
                  b"/apply_test/** [shared]", b"/apply_test/* [shared]",
                  b"/apply_test/target",
                  'commands: ["planned"] → ["old"]'.encode(),
                  'label: "shared" → "old"'.encode(),
                  "gain: 4.0 →".encode(), "untouched: 7 → 42".encode(),
                  b"Overridden (1): /apply_test/sibling",
                  b"Enter/y: confirm write")
        assert "Defined by:" not in term.screen.active_text()
        assert "Overridden (0)" not in term.screen.active_text()
        assert "[exact]" not in term.screen.active_text()

    with Terminal(path, TARGET, effective=True) as term:
        term.wait(b"S: save all")
        # Normal lowercase s still skips all three shared differences.
        term.press(b"s")
        term.wait(b"Skipped shared parameters (3)", "untouched: 7 → 42".encode(),
                  b"/apply_test/**: commands, label", b"/apply_test/*: gain")
        term.press(b"n")
        term.wait(b"Node only", b"S: save all")
        unchanged()
        # A find query must not narrow any bulk scope.
        term.press(b"/\x15gain\r")
        term.wait(b"Find: /gain")
        preview(term)
        term.press(b"\x1b")
        term.wait(b"Node only", b"S: save all")
        unchanged()

        # A truncated impact review cannot be accepted with y.
        preview(term)
        term.resize(60, 8)
        term.wait(b"Scroll to end")
        term.press(b"y")
        assert path.read_bytes() == source
        term.press(b"\r")
        term.wait(b"Scroll to end")
        assert path.read_bytes() == source
        term.resize(150, 100)
        term.wait(b"confirm write")
        term.press(b"n")
        term.wait(b"Node only", b"S: save all")
        unchanged()

        # No partial exact or shared write on invalid input or stale source.
        invalid = source.replace(b"gain: 4.0", b"gain: 4")
        path.write_bytes(invalid)
        term.refresh()
        term.press(b"S")
        term.wait(b"Plan rejected", b"type mismatch", b"file not saved")
        unchanged(invalid)
        path.write_bytes(source)
        term.refresh()
        preview(term)
        stale = source + b"# external edit\n"
        path.write_bytes(stale)
        term.press(b"y")
        term.wait(b"YAML source changed", b"file not saved")
        unchanged(stale)
        path.write_bytes(source)
        term.refresh()

        # One of several changed live values invalidates the entire transaction.
        preview(term)
        external.write_text(f"{TARGET}:\n  ros__parameters:\n    gain: 2.0\n")
        cli("apply", external, TARGET, "-y")
        live = cli("fetch", TARGET)
        term.press(b"y")
        term.wait(b"changed during preflight", b"file not saved")
        unchanged(source, live)
        term.refresh()

        # A real DDS discovery change must fail closed; explicitly review a
        # fresh plan in the fixture if the graph temporarily changed.
        for attempt in range(3):
            preview(term)
            term.press(b"\r")
            outcome = term.wait(b"saved shared definitions",
                                alternatives=((b"visible graph changed", b"file not", b"r: refresh"),))
            if outcome == 0:
                break
            unchanged(source, live)
            term.refresh()
        else:
            raise AssertionError("Bulk Shared Save never obtained a stable reviewed graph")
        term.wait(b"Node only", b"a: apply")
        expected = (source.replace(b'label: "shared"', b'label: "old"')
                    .replace(b'commands: ["planned"]', b'commands: ["old"]')
                    .replace(b"gain: 4.0", b"gain: 2.0")
                    .replace(b"untouched: 7", b"untouched: 42"))
        unchanged(expected, live)
        # A later exact sibling override remains byte-for-byte intact.
        assert b"gain: 9.0" in path.read_bytes()



if __name__ == "__main__":
    # Separate runs give the exact and wildcard scenarios fresh fixtures.
    wildcard_only = sys.argv[1:] == ["--wildcard"]
    wildcard_save = sys.argv[1:] == ["--wildcard-save"]
    shared_save = sys.argv[1:] == ["--shared-save"]
    shared_bulk_save = sys.argv[1:] == ["--shared-bulk-save"]
    assert not sys.argv[1:] or wildcard_only or wildcard_save or shared_save or shared_bulk_save, sys.argv
    # Temporary fixture only; domain and network isolated by CI.
    with tempfile.TemporaryDirectory() as directory:
        directory = Path(directory)
        log = tempfile.TemporaryFile()
        fixture = subprocess.Popen([sys.executable, "-u", "/tests/apply_fixture.py"], stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                if os.pread(log.fileno(), 65536, 0).find(b"APPLY_FIXTURE_READY") >= 0:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("fixture startup timed out")
            if wildcard_only:
                test_wildcard(directory)
            elif wildcard_save:
                test_wildcard_save(directory)
            elif shared_save:
                test_shared_save(directory)
            elif shared_bulk_save:
                test_shared_bulk_save(directory)
            else:
                test(directory)
            transcript = os.pread(log.fileno(), 65536, 0)
            expected_sets = 1 if shared_save or shared_bulk_save else 2 if wildcard_save else 4 if wildcard_only else 5
            assert transcript.count(b"TARGET_SET_ENTERED") == expected_sets, transcript
            assert transcript.count(b"SLOW_SET_ENTERED") == (0 if wildcard_only or wildcard_save or shared_save or shared_bulk_save else 1), transcript
            if shared_bulk_save:
                print("ANBAI_TUI_SHARED_BULK_SAVE_PASS")
            elif shared_save:
                print("ANBAI_TUI_SHARED_SAVE_PASS")
            elif wildcard_save:
                print("ANBAI_TUI_WILDCARD_SAVE_PASS")
            else:
                print("ANBAI_TUI_WILDCARD_APPLY_PASS" if wildcard_only else "ANBAI_TUI_WRITE_PASS")
        finally:
            fixture.kill()
            fixture.wait()
            log.close()
