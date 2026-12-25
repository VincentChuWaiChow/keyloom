#!/usr/bin/env bash
# Prints the SHA-256 of every file committed at a tag or commit, for a release:
#   bash scripts/release-checksums.sh v0.1.0 > SHA256SUMS
# Attach the output to the release. Check it from the unpacked source with
# `sha256sum --check SHA256SUMS`. Do not commit it. Pull requests whose own changes merge
# cleanly would conflict in it whenever they touch the same file or neighbouring ones.
set -euo pipefail
# With CDPATH exported, cd can print a path into the output or enter another directory.
unset CDPATH
cd "$(dirname -- "$0")/.."

if (( $# != 1 )); then echo "Usage: bash scripts/release-checksums.sh <tag-or-commit>" >&2; exit 2; fi
commit=$(git rev-parse --verify "$1^{commit}")
# Older macOS releases have only shasum.
hash=(sha256sum)
command -v sha256sum >/dev/null || hash=(shasum -a 256)

# Reads committed blobs, so local edits and line-ending conversion cannot leak in.
git ls-tree -r -z --name-only "$commit" | while IFS= read -r -d '' path; do
    sum=$(git cat-file blob "$commit:$path" | "${hash[@]}")
    printf '%s  ./%s\n' "${sum%% *}" "$path"
done
