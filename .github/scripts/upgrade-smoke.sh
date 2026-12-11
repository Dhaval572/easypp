#!/usr/bin/env bash
set -euo pipefail

if (( $# != 2 )); then
    printf 'Usage: %s <previous-easypp-binary> <candidate-easypp-binary>\n' "$0" >&2
    exit 2
fi

previous=$(realpath -- "$1")
candidate=$(realpath -- "$2")
workspace=$(mktemp -d)
trap 'rm -rf -- "$workspace"' EXIT
unset DESTDIR

cd "$workspace"
mkdir -p src/bin src/libs/score
printf 'int score();\n' > src/libs/score/score.hpp
printf 'int score() { return 42; }\n' > src/libs/score/score.cpp
printf '#include "score/score.hpp"\nint main() { return score() != 42; }\n' > src/bin/answer.cpp
prefix="$workspace/prefix"

"$previous" install --prefix "$prefix" --release --linkage shared
"$prefix/bin/answer"
test -f "$prefix/include/score/score.hpp"

# Reuse the checkout and build state, then replace a previous installation.
mv src/bin/answer.cpp src/bin/check.cpp
"$candidate" install --prefix "$prefix" --release --linkage shared --override
test ! -e "$prefix/bin/answer"
"$prefix/bin/check"

"$candidate" uninstall --prefix "$prefix"
test ! -e "$prefix/bin/check"
test ! -e "$prefix/lib/libscore.so"
test ! -e "$prefix/include/score/score.hpp"
