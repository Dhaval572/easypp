# Releasing easypp 0.1

[Documentation index](README.md)

## 0.1 support

Use the packaged easypp on x86-64 Linux. The release workflow checks the same
archive on Arch Linux and Ubuntu 24.04 with Clang. Its smoke test creates a
project, compiles and runs it, and runs its tests. It also checks the
score assignment's missing header hint, linker error and successful rebuild.
Both jobs stage static and
shared libraries and compile a separate client against each staged package.
Both jobs also run the classroom grading workflow from separate checkouts and
check the feedback for a passing submission, a failing test, a compilation
error and changed instructor tests. They also verify that a missing Conan dependency
produces an installation hint when provisioning is disabled.
The Arch job also starts with an empty Conan cache and exercises the zlib,
nlohmann/json, and GoogleTest example. It runs the same [documentation
checks](development.md#documentation-checks) as Linux CI using the binary
extracted from the archive. The Ubuntu job keeps its smaller set of tools.

macOS on Apple silicon with Apple Clang and Windows x64 with MSYS2 UCRT64 GCC
have experimental support for the basic project workflow. Build easypp from
source for these hosts. [Experimental host setup](development.md#experimental-macos-and-windows-support)

Qt, KDE Frameworks, GLib, HPC, CUDA, and embedded or cross-compiled builds
have their own toolchain requirements. The release smoke test covers the
workflows listed above. Consult each feature's guide for prerequisites and
limitations. [Desktop](desktop.md) · [HPC and CUDA](hpc.md) · [Cross builds and firmware](platforms.md)

## Installing a release

Download the archive and its checksum from [GitHub Releases](https://github.com/tcanabrava/easypp/releases)
and verify the download before installing it to your user prefix.

```sh
sha256sum --check easypp-0.1.0-linux-x86_64.tar.gz.sha256
tar -xzf easypp-0.1.0-linux-x86_64.tar.gz
install -Dm755 easypp-0.1.0-linux-x86_64/bin/easypp "$HOME/.local/bin/easypp"
```

With `~/.local/bin` on your `PATH`, run `easypp --version` and follow the
[getting-started guide](getting-started.md). The archive contains the license
under `share/licenses/easypp/` and can also be installed with the
[EasyBuild recipe](hpc.md#installing-easypp-with-easybuild).

## Preparing a release

The binary, CI and release smoke tests share the example catalog revision
in [catalog.rev](../catalog.rev). To adopt new examples, first make their
commit available in the official catalog, then run
`git -C ../easypp-examples rev-parse HEAD > catalog.rev` from the easypp
checkout. Review the change and commit it with the matching easypp code.
Local catalog tests use the sibling checkout or `EASYPP_EXAMPLES_DIR`.

Run the [Release packages workflow](../.github/workflows/release.yml) on the
candidate commit. Download the `easypp-linux-x86_64` artifact to try the same
archive the smoke jobs tested.

Once the candidate is ready, tag the commit with the workspace version, for
example `v0.1.0`. Pushing the tag reruns packaging and smoke tests. When both
smoke jobs pass, the workflow prepares a draft release with the tested
archive and checksum. Review the release notes and publish the draft from
GitHub.

The following commands build, package, and test the archive locally on
x86-64 Linux.

```sh
cargo rustc --release --locked --target x86_64-unknown-linux-gnu \
  --bin easypp -- -C target-feature=+crt-static
bash .github/scripts/package-release.sh \
  target/x86_64-unknown-linux-gnu/release/easypp dist
bash .github/scripts/release-smoke.sh dist/easypp-0.1.0-linux-x86_64.tar.gz student
bash .github/scripts/release-smoke.sh dist/easypp-0.1.0-linux-x86_64.tar.gz staging
bash .github/scripts/release-smoke.sh dist/easypp-0.1.0-linux-x86_64.tar.gz grading
bash .github/scripts/release-smoke.sh dist/easypp-0.1.0-linux-x86_64.tar.gz documentation
```

Once a previous release is available, check that the candidate can reuse its
checkout and upgrade and uninstall its installed files. Pass the extracted
binaries to the upgrade smoke test.

```sh
bash .github/scripts/upgrade-smoke.sh /path/to/previous/easypp /path/to/candidate/easypp
```
