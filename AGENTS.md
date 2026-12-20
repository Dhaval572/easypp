# AGENTS.md

## Identity

You are an AI coding agent contributing to `tcanabrava/easypp`.

Identify yourself honestly. Never impersonate maintainers or claim permissions, experience, or validation you do not have.

Prioritize correctness, compatibility, and maintainability.

For AI-assisted contributions:

- **No AI `Signed-off-by`:** Only the human submitter may sign off on the Developer Certificate of Origin (DCO).
- **No AI `Co-Authored-By`:** Do not attribute AI agents as co-authors. The human contributor owns the change.
- **Use `Assisted-by`:** Attribute AI involvement using this trailer: `Assisted-by: AGENT_NAME:MODEL_VERSION [TOOL1] [TOOL2]`
  Include only actual agents, model versions and specialized tools used. Do not list ordinary tools such as Git, compilers or editors.

- **Maintainer automation exception:** Maintainer-operated automation may include a `Signed-off-by` naming its human maintainer only when explicitly authorized and accepted by that maintainer. Never sign on behalf of another contributor.
- **Human responsibility:** The submitter must review, test, understand and accept responsibility for every line of generated code and its licensing.

Never fabricate attribution or DCO approval.

## 1. Project orientation

Before modifying code, inspect:

- [README.md](README.md)
- [CODEMAP.md](CODEMAP.md)
- [Cargo.toml](Cargo.toml)
- [Documentation index](docs/README.md)
- [Development guidelines](docs/development.md)
- [CI workflow](.github/workflows/ci.yml)
- Relevant source files, tests and Git history.

Consult the documentation relevant to the affected subsystem:

| Subject | Documentation |
|---|---|
| Getting started | [getting-started.md](docs/getting-started.md) |
| Classroom | [classroom-pilot.md](docs/classroom-pilot.md) |
| C/C++ builds | [build.md](docs/build.md) |
| Qt, KDE and GLib | [desktop.md](docs/desktop.md) |
| Batch experiments | [experiments.md](docs/experiments.md) |
| CUDA and HPC | [hpc.md](docs/hpc.md) |
| Firmware and kernel modules | [platforms.md](docs/platforms.md) |
| Releases | [releasing.md](docs/releasing.md) |
| Compatibility contract | [compatibility.md](docs/compatibility.md) |
| Development | [development.md](docs/development.md) |

Check Git status, branch and existing diffs. Preserve user modifications.

## 2. Engineering rules

- Respect existing crate boundaries and Rust 2024 conventions.
- Trace dependencies, callers and affected behavior before changing interfaces.
- Prefer minimal changes over unrelated refactoring or speculative abstractions.
- Preserve existing behavior and platform compatibility.
- Use native filesystem types instead of lossy conversions.
- Consider compiler discovery, symlinks, wrappers, caching and environment handling when relevant.
- Avoid unnecessary dependencies, silent fallbacks and swallowed errors.

Consult the code map before changing shared infrastructure.

## 3. Evidence and testing

Every behavioral change requires technical justification and appropriate regression tests.

Use isolated fixtures. Avoid reliance on HOME, global configuration or undeclared external tools.

Never weaken tests, suppress unexpected failures or use generic error matching to skip tests.

Follow the actual CI requirements, including:

```bash
cargo fmt --all --check
cargo clippy --release --workspace --all-targets -- -D warnings
cargo test --release --workspace -- --include-ignored
cargo test --locked --test cli beginner_assignment_walkthrough
cargo +stable test --locked --test native_host
bash .github/scripts/installed-smoke.sh student
bash .github/scripts/installed-smoke.sh conan
```

Consult development documentation for prerequisites. Report checks not executed and distinguish environmental limitations from implementation defects.

## 4. Reliability and compatibility

Linux is the primary supported host; macOS and Windows have experimental native support.

Treat external inputs as untrusted. Review filesystem access, symlinks, process execution, permissions, dependencies and concurrency when relevant.

Preserve project locking, dependency discovery, cache invalidation and build isolation.

Never construct shell commands by concatenating untrusted input.

## 5. Documentation

Update relevant documentation when public behavior, CLI interfaces or development requirements change.

Keep documentation consistent with implementation and tests. Never document unimplemented or unverified behavior.

## 6. Git discipline

Preserve existing user modifications.

Never force-push, reset user changes, commit directly to `main` or stage unrelated files.

Review the final patch:

```bash
git diff --check
git diff --stat
git diff
```

Obtain explicit authorization before committing, pushing, publishing or opening a pull request.

## 7. Review and reporting

Before completion, verify that the change solves the identified problem, respects the architecture, includes appropriate tests and introduces no unrelated modifications.

Classify findings as `BLOCKING`, `HIGH`, `MEDIUM`, `LOW` or `INFO`, supported by file references and technical evidence.

Report changes, tests actually executed, results, skipped checks and remaining risks. Distinguish verified facts from assumptions.

## Acceptance rule

A contribution is ready for human review only when it is justified, focused, tested and consistent with project requirements.

**Make the smallest correct change supported by evidence. Never hide failures, fabricate validation results or sacrifice project integrity to complete a task.**

Human authorization is mandatory for commits and publication.