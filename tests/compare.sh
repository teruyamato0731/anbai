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
cat >"$tmp/robot.yaml" <<'YAML'
/test/controller:
  ros__parameters:
    gain: 1.0
    enabled: true
    count: "-3"
    label: "left\nwheel"
    bits: [true, false]
    speeds: [1.0, -2.0]
    commands: ["go", "stop"]
    file_extra: 5
    unset: true
/other/controller:
  ros__parameters:
    gain: 99.0
YAML
cp "$tmp/robot.yaml" "$tmp/original"
python3 -u /tests/fixture.py >"$tmp/fixture.log" 2>&1 &
fixture_pid=$!
for _ in {1..60}; do
  if grep -Fxq FIXTURE_READY "$tmp/fixture.log"; then break; fi
  kill -0 "$fixture_pid" 2>/dev/null || { cat "$tmp/fixture.log" >&2; exit 1; }
  sleep .2
done
grep -Fxq FIXTURE_READY "$tmp/fixture.log"
/anbai fetch /test/controller >"$tmp/before"
/anbai compare "$tmp/robot.yaml" /test/controller | tee "$tmp/comparison"
/anbai compare "$tmp/robot.yaml" /test/controller --differences-only >"$tmp/filtered"
awk -F '\t' '$2 != "same"' "$tmp/comparison" >"$tmp/expected-filter"
cmp "$tmp/filtered" "$tmp/expected-filter"
/anbai fetch /test/controller >"$tmp/after"
cmp "$tmp/before" "$tmp/after"
cmp "$tmp/robot.yaml" "$tmp/original"
python3 - "$tmp/comparison" <<'PY'
from pathlib import Path
import json
import sys
rows = {json.loads(name): (status, file, live)
        for name, status, file, live in (row.split("\t") for row in Path(sys.argv[1]).read_text().splitlines())}
expected = {
    "gain": ("different", "double:1.0", "double:1.25"),
    "enabled": ("same", "bool:true", "bool:true"),
    "count": ("type_mismatch", 'string:"-3"', "integer:-3"),
    "label": ("same", 'string:"left\\nwheel"', 'string:"left\\nwheel"'),
    "bits": ("same", "bool_array:[true, false]", "bool_array:[true, false]"),
    "speeds": ("same", "double_array:[1.0, -2.0]", "double_array:[1.0, -2.0]"),
    "commands": ("same", 'string_array:["go", "stop"]', 'string_array:["go", "stop"]'),
    "file_extra": ("file_only", "integer:5", "-"),
    "bytes": ("live_only", "-", "byte_array:[0, 255]"),
    "empty": ("live_only", "-", "integer_array:[]"),
    "unset": ("type_mismatch", "bool:true", "not_set:"),
}
assert {k: rows.get(k) for k in expected} == expected, rows
assert list(rows) == sorted(rows), rows
PY
status=0
/anbai compare "$tmp/robot.yaml" /absent/controller >"$tmp/err.out" 2>"$tmp/err.log" || status=$?
[[ $status == 1 && ! -s "$tmp/err.out" && -s "$tmp/err.log" ]]
printf '%s\n' '/test/disabled:' '  ros__parameters:' '    gain: 1.0' >"$tmp/disabled.yaml"
status=0
/anbai compare "$tmp/disabled.yaml" /test/disabled >"$tmp/err.out" 2>"$tmp/err.log" || status=$?
[[ $status == 1 && ! -s "$tmp/err.out" ]]
grep -q 'service discovery timed out' "$tmp/err.log"
echo ANBAI_COMPARE_SMOKE_PASS
