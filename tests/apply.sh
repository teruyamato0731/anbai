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
python3 -u /tests/apply_fixture.py >"$tmp/fixture.log" 2>&1 &
fixture_pid=$!
for _ in {1..60}; do
  if grep -Fxq APPLY_FIXTURE_READY "$tmp/fixture.log"; then break; fi
  kill -0 "$fixture_pid" 2>/dev/null || { cat "$tmp/fixture.log" >&2; exit 1; }
  sleep .2
done
grep -Fxq APPLY_FIXTURE_READY "$tmp/fixture.log"

cat >"$tmp/good.yaml" <<'YAML'
/apply_test/target:
  ros__parameters:
    gain: 2.5
    label: "012"
    commands: ["yes", "1.25"]
YAML
cp "$tmp/good.yaml" "$tmp/original"
/anbai fetch /apply_test/target >"$tmp/before"
/anbai apply "$tmp/good.yaml" /apply_test/target --dry-run | tee "$tmp/plan"
/anbai apply -n "$tmp/good.yaml" /apply_test/target | cmp - "$tmp/plan"
grep -Fxq 'dry-run: 3 parameter(s); no update sent' "$tmp/plan"
/anbai fetch /apply_test/target >"$tmp/after"
cmp "$tmp/before" "$tmp/after"
! grep -q TARGET_SET_ENTERED "$tmp/fixture.log"

# Piped affirmative input must not bypass the terminal requirement.
status=0
printf 'yes\n' | /anbai apply "$tmp/good.yaml" /apply_test/target >"$tmp/out" 2>"$tmp/error" || status=$?
[[ $status == 1 && ! -s "$tmp/out" ]]
grep -F 'confirmation requires a terminal' "$tmp/error"
! grep -q TARGET_SET_ENTERED "$tmp/fixture.log"

interactive_apply() {
  python3 /tests/confirm_pty.py "$1" "$2" "$3"
}
interactive_apply "$tmp/good.yaml" n 1
interactive_apply "$tmp/good.yaml" '' 1
# A concurrent edit after the preview must refuse even an affirmative answer.
cp "$tmp/good.yaml" "$tmp/changed.yaml"
python3 /tests/confirm_pty.py "$tmp/changed.yaml" yes 1 change-source
grep -Fq "gain: 4.5" "$tmp/changed.yaml"
! grep -q TARGET_SET_ENTERED "$tmp/fixture.log"
/anbai fetch /apply_test/target >"$tmp/after"
cmp "$tmp/before" "$tmp/after"

refuse() {
  local status=0
  /anbai apply "$1" "$2" --yes >"$tmp/out" 2>"$tmp/error" || status=$?
  [[ $status == 1 && ! -s "$tmp/out" ]]
  grep -F "$3" "$tmp/error"
}
printf '%s\n' '/apply_test/target:' '  ros__parameters:' '    gain: 2.5' '    missing: 2' >"$tmp/missing.yaml"
refuse "$tmp/missing.yaml" /apply_test/target 'does not exist on the node; no update sent'
printf '%s\n' '/apply_test/target:' '  ros__parameters:' '    gain: 2.5' '    label: true' >"$tmp/wrong.yaml"
refuse "$tmp/wrong.yaml" /apply_test/target 'type mismatch'
! grep -q TARGET_SET_ENTERED "$tmp/fixture.log"
/anbai fetch /apply_test/target >"$tmp/after"
cmp "$tmp/before" "$tmp/after"

printf '%s\n' '/apply_test/target:' '  ros__parameters:' '    gain: 20.0' '    label: "yes"' >"$tmp/reject.yaml"
refuse "$tmp/reject.yaml" /apply_test/target 'atomic update rejected'
/anbai fetch /apply_test/target >"$tmp/after"
cmp "$tmp/before" "$tmp/after"
/anbai apply "$tmp/good.yaml" /apply_test/target --yes | tee "$tmp/applied"
grep -Fxq 'applied 3 parameter(s); verified 3 file parameter(s)' "$tmp/applied"
/anbai fetch /apply_test/target >"$tmp/after"
python3 - "$tmp/after" <<'PY'
from pathlib import Path
import json
import sys
values = {json.loads(name): (kind, value) for name, kind, value in
          (line.split("\t", 2) for line in Path(sys.argv[1]).read_text().splitlines())}
assert values["gain"] == ("double", "2.5"), values
assert values["label"] == ("string", '"012"'), values
assert values["commands"] == ("string_array", '["yes", "1.25"]'), values
assert values["untouched"] == ("integer", "42"), values
PY
/anbai apply "$tmp/good.yaml" /apply_test/target --yes | grep -Fx 'no changes; no request sent' >/dev/null
[[ $(grep -c TARGET_SET_ENTERED "$tmp/fixture.log") == 2 ]]
cmp "$tmp/good.yaml" "$tmp/original"

# An affirmative terminal response really sends one update; check readback.
sed 's/gain: 2.5/gain: 3.5/' "$tmp/good.yaml" >"$tmp/interactive.yaml"
interactive_apply "$tmp/interactive.yaml" yes 0
[[ $(grep -c TARGET_SET_ENTERED "$tmp/fixture.log") == 3 ]]
/anbai fetch /apply_test/target | grep -Fx $'"gain"\tdouble\t3.5' >/dev/null
# No differences: the default works without a terminal or --yes.
/anbai apply "$tmp/interactive.yaml" /apply_test/target | grep -Fx 'no changes; no request sent' >/dev/null
[[ $(grep -c TARGET_SET_ENTERED "$tmp/fixture.log") == 3 ]]

printf '%s\n' '/apply_test/slow:' '  ros__parameters:' '    gain: 2' >"$tmp/slow.yaml"
refuse "$tmp/slow.yaml" /apply_test/slow 'write outcome unknown: response timed out'
for _ in {1..50}; do
  if grep -Fxq SLOW_SET_FINISHED "$tmp/fixture.log"; then break; fi
  sleep .2
done
grep -Fxq SLOW_SET_FINISHED "$tmp/fixture.log"
[[ $(grep -c SLOW_SET_ENTERED "$tmp/fixture.log") == 1 ]]
/anbai fetch /apply_test/slow | grep -Fx $'"gain"\tinteger\t2' >/dev/null

printf '%s\n' '/apply_test/mismatch:' '  ros__parameters:' '    gain: 2' >"$tmp/mismatch.yaml"
refuse "$tmp/mismatch.yaml" /apply_test/mismatch 'atomic update accepted, but readback verification failed'
[[ $(grep -c MISMATCH_SET_ENTERED "$tmp/fixture.log") == 1 ]]
/anbai fetch /apply_test/mismatch | grep -Fx $'"gain"\tinteger\t1' >/dev/null
printf '%s\n' '/apply_test/race:' '  ros__parameters:' '    gain: 2' >"$tmp/race.yaml"
refuse "$tmp/race.yaml" /apply_test/race 'changed during preflight; no update sent'
grep -Fxq PREFLIGHT_VALUE_CHANGED "$tmp/fixture.log"
! grep -q RACE_SET_ENTERED "$tmp/fixture.log"
/anbai fetch /apply_test/race | grep -Fx $'"gain"\tinteger\t3' >/dev/null
echo ANBAI_APPLY_SMOKE_PASS
