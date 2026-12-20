#!/usr/bin/env bash
set -euo pipefail

if (( $# != 2 )); then
    printf 'Usage: %s <release-archive> student|grading|staging|conan|documentation\n' "$0" >&2
    exit 2
fi

scripts=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
archive=$(realpath -- "$1")
file=${archive##*/}
if [[ $file != easypp-*-linux-x86_64.tar.gz ]]; then
    printf 'Unexpected release archive: %s\n' "$file" >&2
    exit 1
fi
version=${file#easypp-}
version=${version%-linux-x86_64.tar.gz}
workspace=$(mktemp -d)
trap 'rm -rf -- "$workspace"' EXIT

(
    cd -- "${archive%/*}"
    sha256sum --strict --check "$file.sha256"
)
tar -xzf "$archive" -C "$workspace"
install_dir="$workspace/${file%.tar.gz}"
test -f "$install_dir/share/licenses/easypp/LICENSE"
test "$("$install_dir/bin/easypp" --version)" = "easypp $version"
export PATH="$install_dir/bin:$PATH"
bash "$scripts/installed-smoke.sh" "$2"
