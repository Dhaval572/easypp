# Easypp priorities after the December review

This assessment compares [the review](https://gist.github.com/vinniefalco/2f59daa1296c3f8cc4f3852ba225528f)
of `ab8a2d0` with checkout `f2544a5`. The visibility changes below have been implemented. The other sections describe recommended follow-up work.

## 1. Make the ordinary workflow a release criterion

The [release workflow](../.github/workflows/release.yml) already packages an
x86-64 Linux archive, runs it on Ubuntu and Arch, and prepares a draft for a
version tag. On December 20, 2026 the [GitHub releases API](https://api.github.com/repos/tcanabrava/easypp/releases)
returned no published releases. Publish a tested archive and checksum, then
verify the public download path before announcing support.
Use the [classroom pilot](classroom-pilot.md) to check that someone starting
from the archive can create, run, break, fix and test a project without Rust
or a source checkout. Record manual interventions and time to the first passing test.

Keep the first-run CI job small. Today the full Linux suite still waits for
ReFrame installation. Commit `47b223f` corrected the executable lookup and
`975daa4` separated documentation checks. Move the ReFrame setup and its tests
to a required job of their own so an installation failure still gets reported
while ordinary build results remain available. Give specialist workflows
independent test results and list their supported environments. Keep existing
HPC functionality available to users who rely on it.

## 2. Separate public compile requirements from final link requirements

The pinned Blockfall example reproduced the [benchmark](../paper/eval/cmake/CMakeLists.txt)
issue. At `f2544a5`, the exported `render` target exposed `game`, `pixelfont`
and SDL2. With [visibility inference](build.md#dependency-visibility),
`easypp export-cmake` generates these requirements automatically.

```cmake
target_link_libraries(render PUBLIC game)
target_link_libraries(render PRIVATE pixelfont PkgConfig::EASYPP_PC_sdl2)
```

A separate consumer included `render.hpp`, took the address of
`blockfall::draw` and linked only to `render`. A temporary compile definition
on `pixelfont` made leakage visible. Both new consumers built and ran.

| Blockfall export | Consumer inherits marker and SDL include path | Consumer links SDL directly |
| --- | --- | --- |
| Original static | Yes | Yes |
| Updated static | No | Yes |
| Updated shared | No | No |

[Installation tests](../tests/cli/install.rs) exercise a separate client using
native and CMake installs, public and private SDK flags, and ordinary and
`--static` pkg-config queries. The static package supplies link arguments
directly because `Requires.private` can still propagate compile flags.
The [consumer regressions](../paper/eval/visibility/README.md) cover ABI
settings, macro expansion, export guards and a relocated SDK. A limited set
of pkg-config providers also uses `Requires.internal` for relocation.
See the [pkg-config limitations](build.md#dependency-visibility).

### Remaining limitations

- An include can identify a provider without establishing ABI compatibility.
  Compare provider versions, compiler targets and ABI-affecting definitions in
  the existing build reports. Test two installations of one library built
  with incompatible settings before promising compatibility checks.
- For optional providers and alternate implementations, exercise the existing
  environment profiles and header pins. Test a change of selection without a
  clean build. Keep the static and shared variants in separate build trees.
- Public header probes cover the current consumer flags. Check additional
  configurations for code selected by optional definitions and generators.
  A header that needs context from its includer can still require conservative
  propagation.

## 3. Qualify native packages one workflow at a time

[Native tests](../tests/native_host.rs) already exercise C and C++ programs,
paths with spaces, test failures, timeouts, rebuilds and cleanup. Package the
same binary tested on each host and repeat the walkthrough from a fresh
installation on Apple silicon with Apple Clang and Windows x64 with MSYS2
UCRT64 GCC. Add a missing-compiler diagnostic, a header edit that rebuilds
only its users, and an external dependency. Publish the exact combinations
that pass. Track MSVC, desktop frameworks and cross builds separately.

## 4. Pilot authoritative Boost dependency metadata

The [system resolver](../crates/deps/src/system.rs) can infer a library name
from a header. A filename cannot establish ABI compatibility, optional
features or a compatible version. Start with the existing Asio KV example
and compare the selected Asio, JSON and Program_options requirements to
those of installed Boost CMake targets. Test header-only use, static and
shared linking, and two prefixes containing different versions.

Prefer provider metadata where available. Report the chosen prefix, version,
definitions, link requirements and fallback reason. Ask Boost maintainers
which missing facts they could publish before designing a new format.
Use an explicit selection for ambiguous providers or runtime plugins.
For projects needing arbitrary target-specific toolchains or language modes,
keep CMake export as the documented handoff and identify any settings it loses.
