#!/usr/bin/env bash
# Which tags crates.sh takes. In an empty repository every tag fails, one it takes only after its form was looked at.
set -euo pipefail
script=$(cd "$(dirname "$0")" && pwd)/crates.sh
empty=$(mktemp -d)
trap 'rm -rf "$empty"' EXIT
git init -q "$empty"
cd "$empty"
wrong=0
refused() { # tag: whether crates.sh refuses it for its form
  # Said first, so that grep does not end before the script has written all
  local said
  said=$(env -u GITHUB_REF -u GITHUB_SHA TAG="$1" BRANCH=main bash "$script" check 2>&1) && return 2
  [[ $said == *"invalid tag"* ]]
}
for tag in v0.8.0 v0.8.0-stage.1 v10.20.30-stage.12 v0.7.1-ces.3; do
  if refused "$tag"; then echo "$tag is to be taken"; wrong=1; fi
done
for tag in 0.8.0 v0.8 v0.8.0-stage v0.8.0-stage. v0.8.0-stage.1.2 v0.8.0-stage.x v0.8.0-stage1 v0.8.0-alpha.1 v0.8.0-beta.1 v0.8.0-rc.1 v0.8.0-stage.1-ces.1 v0.8.0+stage.1 xv0.8.0; do
  if ! refused "$tag"; then echo "$tag is to be refused"; wrong=1; fi
done
[[ $wrong == 0 ]] && echo "the tags are taken and refused as they should"
exit "$wrong"
