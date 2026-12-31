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
target=/apply_test/target
sibling=/apply_test/sibling
cat >"$tmp/shared.yaml" <<'YAML'
/apply_test/*:
  ros__parameters:
    gain: 4.0 # shared
    label: "shared"
/apply_test/sibling:
  ros__parameters:
    gain: 9.0
YAML
cp "$tmp/shared.yaml" "$tmp/original"
/anbai fetch "$target" >"$tmp/before"
/anbai fetch "$sibling" >"$tmp/sibling"
/anbai compare "$tmp/shared.yaml" "$sibling" >"$tmp/sibling-comparison"
/anbai apply "$tmp/shared.yaml" "$target" -n | grep -F 'dry-run: 2 parameter(s)'
status=0
/anbai save "$tmp/shared.yaml" "$target" -n >"$tmp/out" 2>"$tmp/err" || status=$?
[[ $status == 1 && ! -s "$tmp/out" ]]
grep -F 'shared selector' "$tmp/err"
cmp "$tmp/shared.yaml" "$tmp/original"
/anbai fetch "$target" | cmp - "$tmp/before"
! grep -q TARGET_SET_ENTERED "$tmp/fixture.log"

# Only one parameter and one concrete target get a write.
/anbai apply "$tmp/shared.yaml" "$target" --parameter gain --yes | grep -F 'applied 1 parameter(s); verified 1 file parameter(s)'
/anbai fetch "$target" | grep -Fx $'"gain"	double	4.0'
/anbai fetch "$target" | grep -Fx $'"label"	string	"old"'
/anbai fetch "$sibling" | cmp - "$tmp/sibling"
cmp "$tmp/shared.yaml" "$tmp/original"

# Ordinary Save cannot add a key into an existing exact selector.
cp "$tmp/shared.yaml" "$tmp/exact.yaml"
cat >>"$tmp/exact.yaml" <<'YAML'
/apply_test/target:
  ros__parameters:
    gain: 2.0 # exact
YAML
cp "$tmp/exact.yaml" "$tmp/exact-original"
status=0
/anbai save "$tmp/exact.yaml" "$target" -y >"$tmp/out" 2>"$tmp/err" || status=$?
[[ $status == 1 && ! -s "$tmp/out" ]]
grep -F 'shared selector' "$tmp/err"
cmp "$tmp/exact.yaml" "$tmp/exact-original"
/anbai save "$tmp/exact.yaml" "$target" --parameter gain -n | grep -F 'dry-run: 1 parameter(s)'
cmp "$tmp/exact.yaml" "$tmp/exact-original"
/anbai save "$tmp/exact.yaml" "$target" --parameter gain -y | grep -F 'saved 1 parameter(s)'
sed 's/gain: 2.0 # exact/gain: 4.0 # exact/' "$tmp/exact-original" | cmp - "$tmp/exact.yaml"

# Shared Save always names the winning selector and one parameter, and
# audits effective changes, including matching but overridden siblings.
sed 's/gain: 4.0 # shared/gain: 2.0 # shared/' "$tmp/original" >"$tmp/shared.yaml"
cp "$tmp/shared.yaml" "$tmp/shared-before"
/anbai fetch "$target" >"$tmp/live-before"
/anbai save "$tmp/shared.yaml" "$target" --parameter gain --shared-selector '/apply_test/*' -n >"$tmp/plan"
grep -F 'dry-run: 1 parameter(s)' "$tmp/plan"
grep -F 'Shared selector: /apply_test/*' "$tmp/plan"
grep -F 'Visible nodes whose YAML value changes (4)' "$tmp/plan"
grep -F 'Matching but overridden (1)' "$tmp/plan"
grep -F '/apply_test/sibling' "$tmp/plan"
grep -F 'Future matching nodes may also be affected' "$tmp/plan"
cmp "$tmp/shared.yaml" "$tmp/shared-before"
status=0
/anbai save "$tmp/shared.yaml" "$target" --parameter gain --shared-selector '/**' -y >"$tmp/out" 2>"$tmp/err" || status=$?
[[ $status == 1 && ! -s "$tmp/out" ]]
grep -F 'requested winning shared origin' "$tmp/err"
status=0
printf 'yes\n' | /anbai save "$tmp/shared.yaml" "$target" --parameter gain --shared-selector '/apply_test/*' >"$tmp/out" 2>"$tmp/err" || status=$?
[[ $status == 1 && ! -s "$tmp/out" ]]
grep -F 'confirmation requires a terminal' "$tmp/err"
cmp "$tmp/shared.yaml" "$tmp/shared-before"
# This disposable fixture's DDS view may change between the preview and
# commit. For the successful-write case, allow a bounded new explicit
# invocation only after verifying the exact fail-closed outcome.
saved=false
for attempt in {1..3}; do
  status=0
  /anbai save "$tmp/shared.yaml" "$target" --parameter gain --shared-selector '/apply_test/*' -y >"$tmp/out" 2>"$tmp/err" || status=$?
  if [[ $status == 0 ]]; then
    grep -F 'saved shared definition' "$tmp/out"
    saved=true
    break
  fi
  cat "$tmp/err" >&2
  [[ $status == 1 ]]
  grep -F 'visible graph changed since shared preview; file not saved' "$tmp/err"
  cmp "$tmp/shared.yaml" "$tmp/shared-before"
  /anbai fetch "$target" | cmp - "$tmp/live-before"
  /anbai fetch "$sibling" | cmp - "$tmp/sibling"
  [[ $(grep -c TARGET_SET_ENTERED "$tmp/fixture.log") == 1 ]]
done
[[ $saved == true ]]
cmp "$tmp/shared.yaml" "$tmp/original"
/anbai fetch "$target" | cmp - "$tmp/live-before"
/anbai fetch "$sibling" | cmp - "$tmp/sibling"
/anbai compare "$tmp/shared.yaml" "$sibling" | cmp - "$tmp/sibling-comparison"
[[ $(grep -c TARGET_SET_ENTERED "$tmp/fixture.log") == 1 ]]
echo ANBAI_CLI_WILDCARD_PASS
