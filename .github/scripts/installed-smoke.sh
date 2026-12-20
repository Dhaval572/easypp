#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
catalog=${EASYPP_EXAMPLES_DIR:-"$repo/../easypp-examples"}
workspace=$(mktemp -d)
trap 'rm -rf -- "$workspace"' EXIT

case "${1-}" in
    student)
        cd "$workspace"
        easypp --version
        easypp new hello
        cd hello
        easypp info --check
        output=$(easypp run)
        printf '%s\n' "$output"
        grep -Fxq 'Hello, world!' <<<"$output"
        results=$(easypp test 2>&1) || { printf '%s\n' "$results" >&2; exit 1; }
        printf '%s\n' "$results"
        grep -Fq '1 passed; 0 failed' <<<"$results"

        # Follow the first assignment through both errors and recovery.
        cd "$workspace"
        mkdir -p score/src/{bin,libs/score}
        cd score
        printf 'int score(int points);\n' >src/libs/score/score.hpp
        printf '#include "score.hpp"\n#include <iostream>\nint main() { std::cout << score(21); }\n' >src/bin/main.cpp
        if easypp run >include.log 2>&1; then
            echo 'Expected a missing project header' >&2
            exit 1
        fi
        grep -F 'score/score.hpp' include.log
        sed -i 's|score.hpp|score/score.hpp|' src/bin/main.cpp
        if easypp run >link.log 2>&1; then
            echo 'Expected an undefined score function' >&2
            exit 1
        fi
        grep -Ei 'undefined (reference|symbol).*score' link.log
        printf '#include "score.hpp"\nint score(int points) { return points * 2; }\n' >src/libs/score/score.cpp
        output=$(easypp run)
        test "$output" = 42
        ;;
    grading)
        cd "$workspace"
        mkdir -p reference/src/libs/score reference/src/tests
        printf 'int score(int points);\n' >reference/src/libs/score/score.hpp
        printf '#include "score.hpp"\nint score(int points) { return points * 2; }\n' \
            >reference/src/libs/score/score.cpp
        printf '#include "score/score.hpp"\nint main() { return score(21) != 42; }\n' \
            >reference/src/tests/score_test.cpp
        cp -R reference submission
        (
            cd reference
            easypp test --release --no-provision --report
            cp build/release/test-build-report.json expected-tests.json
        )
        cd submission
        grade=(easypp test --release --no-provision --frozen ../reference/expected-tests.json)
        "${grade[@]}" --results passed.md
        grep -Fq '**Passed**' passed.md

        printf '#include "score.hpp"\nint score(int points) { return points; }\n' \
            >src/libs/score/score.cpp
        if "${grade[@]}" --results failed.md; then
            printf 'Expected the incorrect submission to fail its test\n' >&2
            exit 1
        fi
        grep -Fq '**Failed**' failed.md
        grep -Fq '1 failed' failed.md

        printf '#error broken submission\n' >src/libs/score/score.cpp
        if "${grade[@]}" --results broken.md; then
            printf 'Expected the invalid submission to fail compilation\n' >&2
            exit 1
        fi
        grep -Fq '**Error during build**' broken.md

        # Keep the broken source to prove the frozen check runs first.
        printf 'int main() { return 0; }\n' >src/tests/score_test.cpp
        if "${grade[@]}" --results changed-test.md; then
            printf 'Expected frozen grading to reject the changed test\n' >&2
            exit 1
        fi
        grep -Fq 'test_files.src/tests/score_test.cpp differs' changed-test.md
        printf 'Verified passing, failing, build-error and changed-test grading feedback\n'

        cd "$workspace"
        easypp new dependency-check
        cd dependency-check
        printf '[requires]\nzlib/1.3.1\n' > conanfile.txt
        if easypp build --release --no-provision > build.log 2>&1; then
            printf 'Expected the build to require Conan metadata\n' >&2
            exit 1
        fi
        cat build.log
        grep -Fq 'Conan metadata is missing or out of date' build.log
        grep -Fq 'easypp deps install --release' build.log
        test ! -e build/conan
        ;;
    staging)
        mkdir "$workspace/producer"
        cp -R "$catalog/systems/qemu/qemu-cpp/src" "$workspace/producer/"
        cp "$workspace/producer/src/bin/checksum.cpp" "$workspace/client.cpp"
        cd "$workspace/producer"
        for linkage in static shared; do
            DESTDIR="$workspace/$linkage stage" easypp install \
                --prefix /usr --release --linkage "$linkage"
        done
        cd "$workspace"
        rm -r -- "$workspace/producer"
        for linkage in static shared; do
            prefix="$workspace/$linkage stage/usr"
            test -f "$prefix/include/checksum/checksum.hpp"
            test ! -e "$prefix/.easypp-installed.json"
            test ! -e "$prefix/launch.sh"
            if [[ $linkage == static ]]; then
                test -f "$prefix/lib/libchecksum.a"
            else
                test -f "$prefix/lib/libchecksum.so"
            fi
            output=$("$prefix/bin/checksum")
            grep -Fxq 'native checksum: 42' <<<"$output"
            "${CXX:-clang++}" -std=c++23 client.cpp -I "$prefix/include" \
                -L "$prefix/lib" -lchecksum -o client
            output=$(LD_LIBRARY_PATH="$prefix/lib" ./client)
            printf '%s client: %s\n' "$linkage" "$output"
            grep -Fxq 'native checksum: 42' <<<"$output"
        done
        ;;
    documentation)
        doxygen --version
        qdoc6 --version || qdoc --version
        sphinx-build --version
        python3 -c 'import breathe'
        QT_HEADERS=$(pkg-config --variable=includedir Qt6Core)
        export QT_HEADERS
        python3 "$repo/.github/scripts/documentation.py" "$catalog" "$workspace"
        ;;
    conan)
        cp -R "$catalog/default/conan/conan-json" "$workspace/conan-json"
        cd "$workspace/conan-json"
        output=$(easypp run --release)
        printf '%s\n' "$output"
        grep -Fq '"project": "easypp"' <<<"$output"
        results=$(easypp test --release 2>&1) || { printf '%s\n' "$results" >&2; exit 1; }
        printf '%s\n' "$results"
        grep -Fq '1 passed; 0 failed' <<<"$results"
        providers=$(easypp info --release)
        printf '%s\n' "$providers"
        for package in zlib nlohmann_json gtest_main; do
            grep -Fq "$package (Conan)" <<<"$providers"
        done
        ;;
    *)
        printf 'Usage: %s student|grading|staging|conan|documentation\n' "$0" >&2
        exit 2
        ;;
esac
