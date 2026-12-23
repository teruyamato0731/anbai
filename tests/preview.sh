#!/usr/bin/env bash
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
file="$tmp/robot.yaml"
printf '%s\r\n' '# preserve' '/robot/controller:' '  ros__parameters:' '    nested:' '      kp: 1.0 # keep comment' '    label: "試験"' '    enabled: true' '    array: [1, 2]' '/other/controller:' '  ros__parameters:' '    nested.kp: 1.0' >"$file"
cp "$file" "$tmp/original"
chmod a-w "$file"

ok() {
  /anbai preview "$file" /robot/controller "$1" "$2" >"$tmp/preview.out"
  cmp "$file" "$tmp/original"
  grep -Fxq -- "$3" "$tmp/preview.out"
  grep -Fxq -- "$4" "$tmp/preview.out"
}
reject() {
  local status=0
  /anbai preview "$@" >"$tmp/refuse.out" 2>"$tmp/refuse.err" || status=$?
  [[ $status == 1 && ! -s "$tmp/refuse.out" && -s "$tmp/refuse.err" ]]
  cmp "$file" "$tmp/original"
}
ok nested.kp 2.5 '-      kp: 1.0 # keep comment' '+      kp: 2.5 # keep comment'
ok label '"次"' '-    label: "試験"' '+    label: "次"'
ok enabled false '-    enabled: true' '+    enabled: false'

reject "$file" /robot/controller nested.kp 2
reject "$file" /robot/controller nested.kp 1.0
reject "$file" /robot/controller nested.kp '3.0 # injected'
reject "$file" /robot/controller label yes
reject "$file" /robot/controller array 2
reject "$file" /absent/controller nested.kp 2.5

printf '%s\n' '/**:' '  ros__parameters:' '    kp: 1.0' >"$tmp/wildcard.yaml"
reject "$tmp/wildcard.yaml" /robot/controller kp 2.0
printf '%s\n' '/robot/controller:' '  ros__parameters:' '    kp: 1.0' '    kp: 2.0' >"$tmp/duplicate.yaml"
reject "$tmp/duplicate.yaml" /robot/controller kp 3.0
printf '%s\n' '/robot/controller:' '  ros__parameters:' '    nested: {kp: 1.0}' '    nested.kp: 2.0' >"$tmp/collision.yaml"
reject "$tmp/collision.yaml" /robot/controller nested.kp 3.0
# Read-only YAML commands must reject special files promptly and retain
# support for a symlink to a regular input, unlike save's stricter policy.
ln -s "$file" "$tmp/regular-link.yaml"
/anbai preview "$tmp/regular-link.yaml" /robot/controller nested.kp 2.5 >"$tmp/link.out"
grep -Fxq -- '+      kp: 2.5 # keep comment' "$tmp/link.out"
mkfifo "$tmp/fifo.yaml"
ln -s "$tmp/fifo.yaml" "$tmp/fifo-link.yaml"
truncate -s 1048577 "$tmp/oversized.yaml"
printf '\377' >"$tmp/nonutf8.yaml"
printf 'a\0b' >"$tmp/nul.yaml"
for bad in "$tmp" "$tmp/fifo.yaml" "$tmp/fifo-link.yaml" "$tmp/oversized.yaml" "$tmp/nonutf8.yaml" "$tmp/nul.yaml"; do
  for command in preview compare apply; do
    status=0
    if [[ "$command" == preview ]]; then
      timeout 2 /anbai preview "$bad" /robot/controller nested.kp 2.5 >"$tmp/refuse.out" 2>"$tmp/refuse.err" || status=$?
    else
      timeout 2 /anbai "$command" "$bad" /robot/controller >"$tmp/refuse.out" 2>"$tmp/refuse.err" || status=$?
    fi
    [[ $status == 1 && ! -s "$tmp/refuse.out" && -s "$tmp/refuse.err" ]]
  done
done
cmp "$file" "$tmp/original"
echo ANBAI_YAML_SNAPSHOT_SMOKE_PASS
echo ANBAI_YAML_PREVIEW_SMOKE_PASS

