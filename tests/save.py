"""Run save CLI against disposable isolated ROS nodes and YAML files."""
import errno
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import time

import rclpy
from rclpy.node import Node
from rclpy.executors import SingleThreadedExecutor
from rcl_interfaces.srv import GetParameters, ListParameters
from rcl_interfaces.msg import ParameterValue

TARGET = "/save_test/target"
SIBLING = "/save_test/sibling"


def fixture():
    rclpy.init(args=[])
    target = Node("target", namespace="/save_test")
    for name, value in {
        "gain": 1e-8, "zero": -0.0, "label": '012\n試験"\\',
        "quoted": "it's ready", "enabled": True, "limit": -(2**63),
        "unchanged": [1, 2], "live_only": 42,
        "flags": [True, False], "counts": [-2**63, 2, 42],
        "gains": [-0.0, 1.5, 1e-8], "labels": ["it's ready", "keep", 'new: [x]'],
    }.items():
        target.declare_parameter(name, value)
    race = Node("race", namespace="/save_test", start_parameter_services=False)
    calls = 0
    def list_values(request, response):
        response.result.names = ["gain"]
        return response
    def get_values(request, response):
        nonlocal calls
        calls += 1
        response.values = [ParameterValue(type=2, integer_value=2 if calls == 1 else 3)]
        return response
    race.create_service(ListParameters, "~/list_parameters", list_values)
    race.create_service(GetParameters, "~/get_parameters", get_values)
    executor = SingleThreadedExecutor()
    executor.add_node(target)
    executor.add_node(race)
    print("SAVE_FIXTURE_READY", flush=True)
    executor.spin()


def run(*args, input=None, success=True):
    result = subprocess.run(["/anbai", *map(str, args)], input=input, text=True,
                            capture_output=True, timeout=15)
    print(result.stdout, result.stderr, sep="", end="")
    assert (result.returncode == 0) == success, result
    return result


def terminal(path, answer, expected, callback=lambda: None):
    master, slave = pty.openpty()
    process = subprocess.Popen(["/anbai", "save", str(path), TARGET],
                               stdin=slave, stdout=slave, stderr=slave)
    os.close(slave)
    transcript = bytearray()
    answered = False
    deadline = time.monotonic() + 20
    try:
        while time.monotonic() < deadline:
            if not select.select([master], [], [], 0.2)[0]:
                continue
            try:
                chunk = os.read(master, 4096)
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            transcript.extend(chunk)
            if not answered and b"Save these changes? [y/N] " in transcript:
                assert b'Proposed changes from /save_test/target' in transcript
                assert b'"gain"\tdouble\t' in transcript
                callback()
                os.write(master, answer.encode() + b"\n")
                answered = True
        status = process.wait(timeout=2)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)
    text = transcript.decode(errors="replace")
    print(text)
    assert answered and status == expected, text
    return text


def test():
    source = (f"{TARGET}:\r\n  ros__parameters:\r\n"
              '    label: "old" # 試験\r\n    gain: 1.25 # comment\r\n'
              "    zero: 0.0\r\n    quoted: 'old'\r\n    enabled: false\r\n"
              "    limit: 1\r\n    unchanged: [1, 2]\r\n"
              "    flags: [false, false] # flags\r\n"
              "    counts:\r\n      - 1 # first\r\n      - 2 # keep\r\n      - 3\r\n"
              "    gains: [0.0, 1.5, 0.25] # preserve\r\n"
              "    labels: ['old', \"keep\", \"old\"] # labels\r\n"
              f"{SIBLING}:\r\n  ros__parameters:\r\n    gain: 1.25\r\n").encode()
    golden = source.replace(b'label: "old"', 'label: "012\\n試験\\"\\\\"'.encode()).replace(
        b"gain: 1.25 # comment", b"gain: 0.00000001 # comment").replace(
        b"zero: 0.0", b"zero: -0.0").replace(b"quoted: 'old'", b"quoted: 'it''s ready'").replace(
        b"enabled: false", b"enabled: true").replace(b"limit: 1", b"limit: -9223372036854775808").replace(
        b"flags: [false, false]", b"flags: [true, false]").replace(
        b"- 1 # first", b"- -9223372036854775808 # first").replace(b"- 3\r\n", b"- 42\r\n").replace(
        b"gains: [0.0, 1.5, 0.25]", b"gains: [-0.0, 1.5, 0.00000001]").replace(
        b"labels: ['old', \"keep\", \"old\"]", b"labels: ['it''s ready', \"keep\", \"new: [x]\"]")
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "robot.yaml"
        path.write_bytes(source)
        path.chmod(0o640)
        original = path.stat()
        before = run("fetch", TARGET).stdout
        dry = run("save", path, TARGET, "--dry-run").stdout
        assert "dry-run: 10 parameter(s); file not saved" in dry
        assert run("save", "-n", path, TARGET).stdout == dry
        assert path.read_bytes() == source and path.stat().st_ino == original.st_ino
        assert "confirmation requires a terminal" in run("save", path, TARGET, input="yes\n", success=False).stderr
        assert "save cancelled" in terminal(path, "n", 1)
        assert path.read_bytes() == source
        stale = source + b"# external edit\r\n"
        assert "YAML source changed since preview" in terminal(path, "yes", 1, lambda: path.write_bytes(stale))
        assert path.read_bytes() == stale
        path.write_bytes(source)
        assert "saved 10 parameter(s)" in terminal(path, "yes", 0)
        assert path.read_bytes() == golden, (path.read_bytes(), golden)
        assert path.stat().st_mode & 0o777 == 0o640
        assert path.stat().st_ino != original.st_ino
        saved = path.stat()
        assert "no changes; file not saved" in run("save", path, TARGET).stdout
        assert path.stat().st_ino == saved.st_ino
        assert "different" not in run("compare", path, TARGET).stdout
        assert before == run("fetch", TARGET).stdout
        path.write_bytes(source)
        assert "saved 10 parameter(s)" in run("save", path, TARGET, "-y").stdout
        assert path.read_bytes() == golden
        # Round trip through both public commands with the same typed scalar and array
        # values and formatting, keeping the input YAML and other node intact.
        original_path = path.with_name("original.yaml")
        original_path.write_bytes(source)
        golden_path = path.with_name("saved.yaml")
        golden_path.write_bytes(golden)
        assert "applied 10 parameter(s)" in run("apply", original_path, TARGET, "-y").stdout
        changed_live = run("fetch", TARGET).stdout
        assert changed_live != before
        assert '"gain"\tdouble\t1.25' in changed_live
        assert '"zero"\tdouble\t0.0' in changed_live
        assert '"label"\tstring\t"old"' in changed_live
        assert '"live_only"\tinteger\t42' in changed_live
        assert "saved 10 parameter(s)" in run("save", path, TARGET, "-y").stdout
        assert path.read_bytes() == source
        assert run("fetch", TARGET).stdout == changed_live
        assert "applied 10 parameter(s)" in run("apply", golden_path, TARGET, "-y").stdout
        assert run("fetch", TARGET).stdout == before
        assert "saved 10 parameter(s)" in run("save", path, TARGET, "-y").stdout
        assert path.read_bytes() == golden
        assert "no changes; no request sent" in run("apply", path, TARGET).stdout
        assert "no changes; file not saved" in run("save", path, TARGET).stdout
        assert original_path.read_bytes() == source
        assert golden_path.read_bytes() == golden
        original_path.unlink()
        golden_path.unlink()
        assert sorted(p.name for p in Path(directory).iterdir()) == [path.name]
        print("ANBAI_APPLY_SAVE_ROUND_TRIP_PASS")

        # Both length directions, all four types, flow and block, CRLF,
        # an unrelated node and outer comments preserved.
        plain = golden.replace(b" # first", b"").replace(b" # keep\r\n", b"\r\n")
        for resized in (
            plain.replace(b"flags: [true, false]", b"flags: [true]").replace(
                b"      - 42\r\n", b"").replace(
                b"gains: [-0.0, 1.5, 0.00000001]", b"gains: [-0.0]").replace(
                b', "new: [x]"', b''),
            plain.replace(b"flags: [true, false]", b"flags: [true, false, true]").replace(
                b"      - 42\r\n", b"      - 42\r\n      - 9\r\n").replace(
                b"gains: [-0.0, 1.5, 0.00000001]", b"gains: [-0.0, 1.5, 0.00000001, 5.0]").replace(
                b', "new: [x]"', b', "new: [x]", "extra"'),
        ):
            path.write_bytes(resized)
            assert "dry-run: 4 parameter(s); file not saved" in run("save", path, TARGET, "-n").stdout
            assert path.read_bytes() == resized
            assert "saved 4 parameter(s)" in run("save", path, TARGET, "-y").stdout
            assert path.read_bytes() == plain
            assert run("fetch", TARGET).stdout == before

        # Resizing commented arrays is allowed; only the rewritten array's
        # item comments may disappear, not outer comments or other parameters.
        commented = golden.replace(b"      - 42\r\n", b"      - 42 # last\r\n      - 9 # removed\r\n")
        path.write_bytes(commented)
        dry = run("save", path, TARGET, "-n").stdout
        assert "dry-run: 1 parameter(s); file not saved" in dry
        assert "may remove item comments" in dry
        assert path.read_bytes() == commented
        assert "saved 1 parameter(s)" in run("save", path, TARGET, "-y").stdout
        assert path.read_bytes() == plain
        assert run("fetch", TARGET).stdout == before

        for bad, reason in (
            (source.replace(b"gain: 1.25 #", b"gain: 1 #"), "type mismatch"),
            (source.replace(b"gains: [0.0, 1.5, 0.25]", b"gains: [0.0, 1.5, 2.5e-1]"), "canonical decimal"),
            (source.replace(b"labels: ['old',", b"labels: [old,"), "unsupported changed source form"),
            (source.replace(b"limit: 1", b"missing: 1"), "missing on node"),
            (source.replace(b"gain: 1.25 #", b"gain: 1.25e0 #"), "canonical decimal"),
        ):
            path.write_bytes(bad)
            result = run("save", path, TARGET, "--yes", success=False)
            assert reason in result.stderr, result
            assert path.read_bytes() == bad
            assert run("fetch", TARGET).stdout == before
        path.write_bytes(source)
        link = path.with_name("link.yaml")
        link.symlink_to(path)
        run("save", link, TARGET, "-y", success=False)
        link.unlink()
        link.hardlink_to(path)
        run("save", path, TARGET, "-y", success=False)
        link.unlink()
        path.chmod(0o440)
        run("save", path, TARGET, "-y", success=False)
        path.chmod(0o640)
        os.setxattr(path, "user.anbai-test", b"present")
        run("save", path, TARGET, "-y", success=False)
        os.removexattr(path, "user.anbai-test")
        assert path.read_bytes() == source
        changed = b"/save_test/race:\n  ros__parameters:\n    gain: 1\n"
        path.write_bytes(changed)
        result = run("save", path, "/save_test/race", "-y", success=False)
        assert "changed during preflight" in result.stderr
        assert path.read_bytes() == changed
        assert sorted(p.name for p in Path(directory).iterdir()) == [path.name]
    print("ANBAI_SAVE_SMOKE_PASS")


if __name__ == "__main__":
    if "--fixture" in sys.argv:
        fixture()
    else:
        process = subprocess.Popen([sys.executable, "-u", __file__, "--fixture"], stdout=subprocess.PIPE, text=True)
        try:
            assert select.select([process.stdout], [], [], 15)[0], "fixture startup timeout"
            assert process.stdout.readline().strip() == "SAVE_FIXTURE_READY"
            test()
        finally:
            process.kill()
            process.wait()
