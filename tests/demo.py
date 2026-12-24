"""Verify the shipped demo node/YAML with the actual binary and ROS CLI."""
from pathlib import Path
import select
import subprocess
import sys
import tempfile


def command(*args):
    result = subprocess.run(list(map(str, args)), capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result
    return result.stdout


TARGET = "/anbai_demo/controller"

if __name__ == "__main__":
    fixture = subprocess.Popen(
        [sys.executable, "-u", "/examples/demo_node.py"], stdout=subprocess.PIPE, text=True
    )
    try:
        assert select.select([fixture.stdout], [], [], 15)[0], "demo startup timeout"
        assert fixture.stdout.readline().strip() == f"ANBAI_DEMO_READY {TARGET}"
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "robot.yaml"
            original = Path("/examples/robot.yaml").read_bytes()
            path.write_bytes(original)
            all_rows = command("/anbai", "compare", path, TARGET)
            assert '"retry_count"\tsame\tinteger:3\tinteger:3' in all_rows
            description = ("Velocity feedforward calibration measured across the full operating range; "
                           "verify the final calibration checkpoint before applying new gains.")
            samples = list(range(1001, 1017))
            assert (f'"calibration.velocity_feedforward.reference_description"\tsame\t'
                    f'string:"{description}"\tstring:"{description}"') in all_rows
            assert (f'"calibration.velocity_samples"\tsame\t'
                    f'integer_array:{samples}\tinteger_array:{samples}') in all_rows
            comparison = command("/anbai", "compare", path, TARGET, "--differences-only")
            assert comparison.count("\tdifferent\t") == 3
            assert "applied 3 parameter(s)" in command("/anbai", "apply", path, TARGET, "-y")
            assert path.read_bytes() == original
            assert not command("/anbai", "compare", path, TARGET, "--differences-only").count("\tdifferent\t")
            assert "successful" in command("ros2", "param", "set", "--no-daemon", "--spin-time", "2.0", "--timeout", "5", TARGET, "gain", "2.5")
            assert "saved 1 parameter(s)" in command("/anbai", "save", path, TARGET, "-y")
            assert path.read_bytes() == original.replace(b"gain: 1.0 #", b"gain: 2.5 #")
            assert '"gain"\tdouble\t2.5' in command("/anbai", "fetch", TARGET)
        print("ANBAI_DEMO_PASS")
    finally:
        fixture.kill()
        fixture.wait()
