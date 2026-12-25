#!/usr/bin/env bash
set -euo pipefail
tmp=$(mktemp -d)
fixture_pid=
cleanup() {
  if [[ -n $fixture_pid ]]; then
    kill -KILL "$fixture_pid" 2>/dev/null || true
    wait "$fixture_pid" 2>/dev/null || true
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT
/anbai --help | grep 'Usage:' >/dev/null
# Version is available even with invalid ROS context settings.
version=$(ROS_DOMAIN_ID=invalid /anbai --version)
[[ $version =~ ^anbai\ [0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$ ]]
[[ $(ROS_DOMAIN_ID=invalid /anbai -V) == "$version" ]]
status=0
/anbai fetch relative >"$tmp/invalid.out" 2>"$tmp/invalid.err" || status=$?
[[ $status == 2 && ! -s $tmp/invalid.out ]]
python3 -u /tests/fixture.py >"$tmp/fixture.log" 2>&1 &
fixture_pid=$!
for _ in {1..60}; do
  if grep -Fxq FIXTURE_READY "$tmp/fixture.log"; then break; fi
  kill -0 "$fixture_pid" 2>/dev/null || { cat "$tmp/fixture.log" >&2; exit 1; }
  sleep .2
done
grep -Fxq FIXTURE_READY "$tmp/fixture.log"
for _ in {1..3}; do
  /anbai nodes >"$tmp/nodes"
  if grep -Fxq /test/controller "$tmp/nodes" && grep -Fxq /other/controller "$tmp/nodes"; then break; fi
done
grep -Fxq /test/controller "$tmp/nodes"
grep -Fxq /other/controller "$tmp/nodes"
if grep -q anbai_cli_ "$tmp/nodes"; then exit 1; fi
/anbai fetch /test/controller | tee "$tmp/target"
/anbai fetch /other/controller | tee "$tmp/sibling"
python3 - "$tmp/target" "$tmp/sibling" <<'PY'
from pathlib import Path
import json
import sys
target, sibling = [dict((json.loads(name), (kind, val))
                        for name, kind, val in (row.split("\t", 2)
                        for row in Path(path).read_text().splitlines()))
                   for path in sys.argv[1:]]
expected = {
    "enabled": ("bool", "true"), "gain": ("double", "1.25"),
    "count": ("integer", "-3"), "label": ("string", json.dumps("left\nwheel")),
    "bits": ("bool_array", "[true, false]"), "speeds": ("double_array", "[1.0, -2.0]"),
    "commands": ("string_array", '["go", "stop"]'), "bytes": ("byte_array", "[0, 255]"),
    "empty": ("integer_array", "[]"), "unset": ("not_set", ""),
}
assert {key: target.get(key) for key in expected} == expected, target
assert sibling["gain"] == ("double", "99.0") and "enabled" not in sibling, sibling
assert list(target) == sorted(target), target
PY
status=0
/anbai fetch /test/disabled >"$tmp/disabled.out" 2>"$tmp/disabled.err" || status=$?
[[ $status == 1 && ! -s $tmp/disabled.out ]]
grep -Fxq 'anbai: service discovery timed out: /test/disabled/list_parameters' "$tmp/disabled.err"
status=0
/anbai fetch /test/slow >"$tmp/slow.out" 2>"$tmp/slow.err" || status=$?
[[ $status == 1 && ! -s $tmp/slow.out ]] || { cat "$tmp/slow.err" >&2; exit 1; }
grep -Fx 'anbai: response timed out: /test/slow/get_parameters' "$tmp/slow.err"
grep -Fx 'SLOW_GET_ENTERED' "$tmp/fixture.log"
echo ANBAI_READ_ONLY_SMOKE_PASS
