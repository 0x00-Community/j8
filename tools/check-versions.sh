#!/usr/bin/env bash
# Usage: tools/check-versions.sh [X.Y.Z]
# Every workspace crate must take `version.workspace = true`, carry the same version (X.Y.Z when given, otherwise
# the version of `j8`), and depend on the other workspace crates at that version.
set -euo pipefail

meta=$(cargo metadata --no-deps --format-version 1)
expected=${1:-$(jq -r '.packages[] | select(.name == "j8") | .version' <<<"$meta")}
fail=0

while read -r name version manifest; do
  if [[ $version != "$expected" ]]; then
    echo "::error file=$manifest::$name is $version, expected $expected"
    fail=1
  fi
  if ! grep -Eq '^version\.workspace[[:space:]]*=[[:space:]]*true' "$manifest"; then
    echo "::error file=$manifest::$name must take version.workspace = true"
    fail=1
  fi
done < <(jq -r '.packages[] | "\(.name) \(.version) \(.manifest_path)"' <<<"$meta")

while read -r package dependency requirement; do
  if [[ $requirement != "^$expected" && $requirement != "=$expected" ]]; then
    echo "::error::$package depends on $dependency $requirement, expected $expected"
    fail=1
  fi
done < <(jq -r '[.packages[].name] as $members | .packages[] | .name as $p | .dependencies[] | select(.name as $n | $members | index($n)) | "\($p) \(.name) \(.req)"' <<<"$meta")

if [[ $fail == 0 ]]; then
  echo "all $(jq '.packages | length' <<<"$meta") workspace crates are at $expected"
fi
exit $fail
