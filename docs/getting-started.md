# Getting started

[Documentation index](README.md)

## Your first assignment

After [installing easypp](development.md#building-easypp) and a C++ compiler, create
`src/bin/main.cpp` in an empty directory. This is the entire project at first.

```cpp
#include <iostream>

int main() { std::cout << 42 << '\n'; }
```

Run `easypp run`. It compiles the program and prints `42`.

Create `src/libs/score/score.hpp` containing `int score(int points);`.
Replace the body of `main` with
`std::cout << score(21) << '\n';` and add `#include "score.hpp"`.
Run `easypp run` again. The compiler reports a missing header, and
easypp points you to `#include "score/score.hpp"`. Change the include
and rerun. Now compilation succeeds, and the linker reports that
`score(int)` has no definition.

Add `src/libs/score/score.cpp` to supply that definition.

```cpp
#include "score.hpp"

int score(int points) { return points * 2; }
```

`easypp run` prints `42` again. To check the library independently, create
`src/tests/score_test.cpp`.

```cpp
#include "score/score.hpp"

int main() { return score(21) == 42 ? 0 : 1; }
```

Run `easypp test`. A test passes when its program returns zero. If the
toolchain itself fails, use `easypp info --check`. To inspect a failed build
command, rerun it with `--verbose`.

Use `easypp test --list` to see the test executables without compiling.
`easypp test score --list` previews the same name filter used by
`easypp test score`. Both commands select tests whose executable names contain
`score`. Easypp skips the other test targets during dependency discovery and
runs generator jobs only for selected components and project libraries.

Use `easypp build --tests` to compile test executables for a later run.
This also works with cross-compilation.

## Grading an assignment

Use the score assignment above as a reference solution. Give students the
library interface and a public test they can run with `easypp test`. For
grading, use your own copy of `src/tests` in a separate checkout of each
submission.

On the grading machine, run the instructor's tests against the reference
solution and save the report. Here the reference checkout is named
`reference`.

```sh
cd reference
easypp test --release --report
cp build/release/test-build-report.json expected-tests.json
```

Once the reference tests pass, use the same test files and build options in
the student's checkout. In this example, `submission` is next to
`reference`. Use a fresh results filename for each attempt.

```sh
cd ../submission
easypp test --release --frozen ../reference/expected-tests.json --results feedback.md
```

- A failed test in `feedback.md` means the executable ran and returned a
  failure. A timeout is reported separately.
- An error during setup or build means grading stopped before the tests ran.
  Check the message in the report and the diagnostics in the terminal.
- A frozen mismatch identifies which part of the recorded build changed, such
  as the compiler, a library version, or a test file. Check that the
  submission has the instructor's tests and that the grading machine has
  the reference dependencies available.

Use `--results results.json` in place of `--results feedback.md` for batch
grading. See the [build environment guide](build.md#comparing-build-environments)
for the fields in each report and how dependency provisioning works in frozen
mode.

## Project layout and commands

```text
project_root/
    src/
        thirdparty/          third-party headers, added with -isystem
        libs/
            static_lib1/     -> build/<profile>/lib/libstatic_lib1.a
            static_lib2/
        bin/
            first_exec.cpp   -> build/<profile>/bin/first_exec
            second_exec/     a folder = one multi-file executable
        tests/
            first_test.cpp   -> passes when it exits with 0
```

```sh
easypp new hello && cd hello
easypp run                # build and run (pick one with `easypp run <name>`)
easypp test               # build and run src/tests: in parallel, 60 s limit each
easypp debug [name]       # build and start a program or test under lldb
easypp fmt [--check]      # format with clang-format (--check: report only)
easypp lint                # check for common bugs with clang-tidy
easypp export-cmake       # write CMake build files for the same project
easypp build --explain    # show why outputs need rebuilding
easypp build --release    # -O2 -DNDEBUG instead of -O0 -g
easypp info               # what was discovered, and what links to what
easypp info --check       # check the toolchain and project dependencies
easypp clean
```

Commands accept unambiguous prefixes, so `easypp r` runs the default program and
`easypp deps i` installs dependencies. `easypp completions <shell>` prints a
completion script for bash, zsh, fish, elvish and powershell. It works outside
a project and skips the project environment unless you supply `--env`.
Use the following commands to install it for your shell.

```sh
# bash
mkdir -p ~/.local/share/bash-completion/completions
easypp completions bash > ~/.local/share/bash-completion/completions/easypp
# zsh, after adding ~/.zsh/completions to fpath before compinit
mkdir -p ~/.zsh/completions && easypp completions zsh > ~/.zsh/completions/_easypp
# fish
mkdir -p ~/.config/fish/completions
easypp completions fish > ~/.config/fish/completions/easypp.fish
```

Run `easypp --help` to list commands. Use `easypp help run` for a command's
options or `easypp help deps add` for a nested command.

Use `easypp run <name>` or `easypp debug <name>` to discover and build a
specific executable with the project libraries. A named debug target can
also be a test executable.

`easypp info --check` works before you create a project. Inside a project it also
checks the tools and libraries it can infer from the sources, including Qt,
OpenMP, CUDA, Conan, firmware boards and Linux kernel build trees. It reports
required fixes without creating project build files or installing packages.
Use `--release` to check the Release profile.

Use `easypp info --explain` to see which project files include each
external header and how easypp chooses an installed provider. It shows the
matching header paths for the selected provider and competing packages, plus
any loaded HPC modules. The explanation uses the current environment.
