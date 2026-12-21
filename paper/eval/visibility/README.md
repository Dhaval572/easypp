# Dependency visibility counterexamples

These small C++ projects test what a library consumer actually receives.
Each case runs with static and shared project libraries. The driver creates
its own SDK, builds the project, installs it, runs its program, and builds
two more clients against the installed package via pkg-config and CMake.

## Reproduce

Run from the Easypp repository root on Linux with Python 3, Clang using
libstdc++, ar, pkgconf 3.0.11 as pkg-config, CMake 3.25 or newer and Ninja on PATH.

```sh
cargo build --locked --bin easypp
python3 paper/eval/visibility/check.py target/debug/easypp --keep
python3 paper/eval/visibility/check.py target/debug/easypp --backend cmake --keep
```

The default backend runs `easypp install`. The CMake backend runs
`easypp export-cmake` and builds the generated install target.
For one example, append `--case short_enum` to either command. With
`--keep`, the printed directory contains a project at `<linkage>/<case>/`.
Read its `log` for the commands, diagnostics and exit codes. The SDK's
pkg-config files live in `sdk/pc` or, after relocation, `relocated/pc`.

The driver returns 1 on an unexpected outcome. A row marked `rejected`
requires Easypp to exit with the expected diagnostic before creating the
installation prefix. A dash means that the client check does not apply.

## Regression checks

The Linux CI job runs both commands. Each backend runs all twenty cases
with both linkages. The fourteen successful cases must run the project program
and both independent clients. The remaining six must fail during discovery.

| Case | Expected outcome |
| --- | --- |
| `private_control` | The SDK definition stays private. |
| `short_enum` | The client and library agree on enum size. |
| `string_abi` | All clients link and call the function returning `std::string`. |
| `forwarded_abi` | Forward the libstdc++ ABI from a grouped `-Wp,` argument while keeping the other definition private. Reject an SDK that cancels the ABI setting for a static client. |
| `bare_abi` | Export a bare ABI definition as `=1` and accept the equivalent explicit definition when a CMake client rediscovers the SDK. |
| `response_sdk` | Detect a change to the ABI in a nested SDK response file during an ordinary CMake rebuild of a static client. |
| `undefine_abi` | Reject a source flag that undefines the SDK’s required libstdc++ ABI macro. |
| `response_override` | Reject an enum size override in a nested response file used only by the library. |
| `conflicting_abi` | Reject two packages sharing an include directory with opposite enum settings. Name both packages and flags. |
| `client_override` | Reject a conflicting per-source flag and identify the client source. |
| `macro_header` | Reject a macro-expanded private include and identify both files. |
| `macro_sdk` | Discover an SDK through a macro and forward its public definition. |
| `macro_sdk_private` | Reject a private include activated by the newly discovered SDK definition. |
| `export_guard` | Accept a private include visible only to the producer. |
| `readme` | Ignore a Markdown example containing a private include. |
| `unrelated_macro` | An implementation macro leaves the private SDK definition local. |
| `moved_sdk` | Both installed clients link after the SDK moves and `PKG_CONFIG_PATH` changes. |
| `switched_sdk` | CMake rejects a conflicting SDK for the installed static archive. The shared client still runs. |
| `added_abi` | Reject an SDK that adds `-fshort-enums` to a previously empty set of ABI flags. |
| `overridden_abi` | Reject an SDK that declares the original flag followed by its opposite. |

`switched_sdk` builds two real archives that both advertise `probesdk`
version 1. One uses `-fshort-enums`, the other uses `-fno-short-enums`.
The two additional SDK checks vary the flags on the same pair of archives.
After checking the original clients, the driver configures a fresh CMake
client with the second SDK. For the static case, the CMake column reads
`ok` only if configuration fails with the diagnostic naming the package
and the changed flag. The shared case must build and run with the second
SDK on the search path.

The SDK in `moved_sdk` has only an include path in its compiler flags.
The static pkg-config test depends on pkgconf's handling of
`Requires.internal`. See [the visibility rules and limits](../../../docs/build.md#dependency-visibility).

## Original failures

Compared a clean build of `f2544a5` with the visibility implementation in
its initial form on Linux x86-64 using Clang 23.1.7, CMake 4.5.2 and
pkg-config 3.0.11. Both install backends produced the same outcomes.
The results apply to both linkages except where indicated.

| Case | Before | Initial visibility inference |
| --- | --- | --- |
| `private_control` | SDK definition leaks | Passes all three clients |
| `short_enum` | Sizes agree | Every client reports 4 bytes, library reports 1 |
| `string_abi` | Links | Program fails to link against the library |
| `macro_header` | Installed clients build | In-tree program runs, both installed clients fail to compile |
| `export_guard` | Builds | Discovery rejects a producer-only include |
| `readme` | Builds | Discovery rejects a Markdown example |
| `unrelated_macro` | SDK definition leaks | SDK definition still leaks |
| `moved_sdk` | Relocation works | Static pkg-config client fails to link. CMake and shared clients work |
