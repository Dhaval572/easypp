# Building and contributing to easypp

[Documentation index](README.md)

## Experimental macOS and Windows support

The native CI jobs exercise project creation, builds with static and shared
project libraries, no-op rebuilds, running C and C++ programs, test reporting,
and clean builds in both Debug and Release. Use Apple Clang from the Xcode
Command Line Tools on macOS. On Windows, install
`mingw-w64-ucrt-x86_64-gcc` in MSYS2 and put the UCRT64 `bin` directory on
`PATH`. Set `CC=gcc` and `CXX=g++` if another compiler takes precedence.
`CC` and `CXX` may carry driver arguments, as in `CXX="zig c++"`.
Build easypp itself with stable Rust using `cargo install --locked --path .`.

Start with `easypp new hello`, then use `easypp build`, `easypp run`, and
`easypp test` from the generated directory. Debug builds on these two hosts
use debug symbols with sanitizers disabled. Windows also uses in-memory
dependency discovery, while normal incremental compiler output is reused.

Use `--linkage shared` on `build`, `run`, `test` and `install` for macOS dylibs or
Windows DLLs. See [Shared libraries](build.md#shared-libraries) for output paths.

Run `easypp install --release` to create a [runnable folder](build.md#installing-a-project)
in `install/`. Move the whole folder and start a program from `bin/`. On
macOS, keep `install_name_tool` and `codesign` available for relocating
external dylibs.

Linux remains the supported host for system-wide installation, HPC, CUDA,
and embedded or cross-compiled targets. External
package and desktop framework combinations are outside the native smoke
test matrix.

## Building easypp

```sh
cargo install --locked --path .
```

The [code map](../CODEMAP.md) covers the Cargo workspace, how commands reach the
build engine, and where to make changes.

Use `cargo test -p easypp-build` to test the build engine on its own.
Run `cargo test` from the repository root after installing the dependencies
listed in the [CI workflow](../.github/workflows/ci.yml). The test suite
copies every project from the example catalog into a temporary directory, builds it
from scratch, and runs its tests. The Conan example installs the dependencies
recorded in its manifest, so a fresh Conan cache may need network access.
Check out the [example catalog](https://github.com/tcanabrava/easypp-examples)
at `../easypp-examples`, or point the tests at another checkout using
`EASYPP_EXAMPLES_DIR`.
Use `cargo test -- --include-ignored` to also run the focused integration
tests that require additional tools.

The beginner CI job also installs easypp into a temporary prefix. It uses
that executable to create, run, and test a new project, then runs the Conan
example with a fresh package cache. To repeat the smoke tests with your own
installed executable on PATH, run the commands below from the repository root.

```sh
bash .github/scripts/installed-smoke.sh student
bash .github/scripts/installed-smoke.sh conan
```

Run `cargo +nightly miri test` to check the unit tests that work with
Miri's default isolation. Keep using native `cargo test` for the
filesystem and database tests and for the CLI suite, which starts external
programs.

### ReFrame checks

The ReFrame job runs independently of the main Linux suite. It checks that
the runner is on `PATH` because some integration tests skip live execution
when the runner is missing. To run both the CLI and runner tests locally
on Linux, use the same pinned version as CI.

```sh
pipx install reframe-hpc==4.11.1
export PATH="$(pipx environment --value PIPX_BIN_DIR):$PATH"
reframe --version
cargo test --locked --workspace "reframe::" -- --include-ignored
```

### Documentation checks

The Documentation job runs independently of the full Linux build. It requires
Doxygen, [MrDocs 2026.11.10](https://github.com/cppalliance/mrdocs/releases/tag/2026.11.10),
Qt 6 QDoc, Qt Core headers discoverable by pkg-config, and Sphinx
with Breathe in the active Python 3 environment. To run the same checks
locally from the repository root, use the following commands.

```sh
cargo test --locked --test cli "documentation::" -- --include-ignored
PATH="$PWD/target/debug:$PATH" bash .github/scripts/installed-smoke.sh documentation
```

The CLI tests exercise MrDocs with headers alone and with Easypp's compilation
database. They skip these cases when `mrdocs` is missing from `PATH`.
The installed command check builds Life, Asio KV and Qt Tasks documentation from fresh copies
of the pinned catalog. It also builds the Life and Qt Tasks test references.
It checks rendered code from tests, C++ symbols, linked files and local anchors.
The only anchor exception is Doxygen's generated alphabet shortcuts on short
member lists, where the corresponding letter headings can be absent.
