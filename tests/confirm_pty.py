"""Exercise the real confirmation path with a Linux pseudo-terminal."""
import errno
import os
import pty
from pathlib import Path
import select
import subprocess
import sys
import time

path, answer, expected, *options = sys.argv[1:]
assert options in ([], ["change-source"])
master, slave = pty.openpty()
process = subprocess.Popen(
    ["/anbai", "apply", path, "/apply_test/target"],
    stdin=slave, stdout=slave, stderr=slave,
)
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
            if error.errno == errno.EIO:  # child closed the slave
                break
            raise
        if not chunk:
            break
        transcript.extend(chunk)
        if not answered and b"Apply these changes? [y/N] " in transcript:
            assert b'Proposed changes to /apply_test/target:' in transcript
            assert b'"gain"\tdouble\t' in transcript
            if options:
                source = Path(path)
                source.write_text(source.read_text().replace("gain: 2.5", "gain: 4.5"))
            os.write(master, answer.encode() + b"\n")
            answered = True
    status = process.wait(timeout=2)
finally:
    if process.poll() is None:
        process.kill()
        process.wait()
    os.close(master)

output = transcript.decode(errors="replace")
print(output)
assert answered, output
assert status == int(expected), (status, output)
if status == 0:
    assert "applied 1 parameter(s); verified 3 file parameter(s)" in output, output
elif options:
    assert "YAML source changed since preview; no update sent" in output, output
else:
    assert "apply cancelled; no update sent" in output, output
