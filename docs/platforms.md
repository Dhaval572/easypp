# Firmware, kernel modules, and QEMU

[Documentation index](README.md)

## Bare-metal firmware

Put each firmware image in `src/firmware/<board>/`. The folder name selects
the board: either a built-in board, or one the project defines in
`src/firmware/<board>/board.toml` (see [Custom boards](#custom-boards)).
The built-in board is QEMU's Cortex-M3 `mps2-an385`, which uses the Arm
bare-metal GCC toolchain (`arm-none-eabi-gcc` and `arm-none-eabi-g++`).
Firmware defaults to freestanding compilation. C++ exceptions and RTTI
are disabled.

```sh
easypp build --board mps2-an385
easypp run --board mps2-an385
```

Without `--board`, `build` builds the discovered board folders. Use
`exclude = ["src/firmware/other"]` in `easypp.conf` to skip a board.
An explicit build or run of an excluded board reports an error. `run` infers
the board for a firmware project with one board folder. In a mixed project,
use `--board` to select firmware for `run`. Libraries included from
`src/libs` are compiled for the board and can also have host-side tests.

For a [generator job](build.md#project-specific-generators) in
`easypp/generate.py`, use the board directory as its component.

```json
[{"name": "pins", "component": "src/firmware/mps2-an385", "outputs": ["pins.h", "pins.c"]}]
```

Both `build` and `run` make `#include "pins.h"` available and compile
`pins.c` for the board. Firmware also uses generated sources and headers
from libraries, plus the project's `exclude` and `[[compile]]` rules.

By default the board profile provides the linker script, vector table, and
reset handler. Startup initializes `.data` and `.bss`, calls the functions in
the preinitialization and initialization arrays, then calls `main()`.

To own the reset sequence, put C, C++, or assembly files in
`src/firmware/<board>/startup/`. This replaces the profile startup for that
board. With the default linker script, define `Reset_Handler` and place the
vector table in `.isr_vector` or `.vectors`. If you also need a different
memory layout, put `link.ld` in the same folder. Custom startup is responsible
for initializing any RAM and C++ constructors its application uses.

### Custom boards

A board definition is a small TOML file. Built-in boards live in
[`boards.toml`](../crates/platforms/src/firmware/boards.toml). A project adds
its own in `src/firmware/<board>/board.toml`, with no change to easypp:

```toml
# src/firmware/my-stm32/board.toml
description = "STM32F407 discovery board"
triple  = "arm-none-eabi"            # runs arm-none-eabi-gcc, -g++, -objcopy
cflags  = ["-mcpu=cortex-m4", "-mthumb", "-mfpu=fpv4-sp-d16", "-mfloat-abi=hard"]
ldflags = []                         # extra link flags, after the objects
outputs = ["bin", "hex"]             # also write firmware.bin and firmware.hex
run = { command = ["probe-rs", "run", "--chip", "STM32F407VG", "{elf}"] }
```

By default, a custom board supplies its reset handler and vector table in
`startup/` and its memory layout in `startup/link.ld`. Use `linker_script`
to select a different script by absolute path or a path relative to
`board.toml`. Use `startup = "external"` when a linked runtime supplies the
entry point. With both settings, no `startup/` directory is required.

Use `startup = "driver"` when the compiler driver supplies the startup
objects, linker script and runtime libraries. Easypp leaves the linker and
hosted or freestanding defaults to the driver. It still passes the board's
`cflags` and `ldflags` and uses the C++ driver if the board or a linked
library has C++ sources. Omit `linker_script` and local startup sources
in this mode.

To start from a built-in board, set `extends`. Each project key replaces
the corresponding value from the base board, including entire lists.

```toml
# src/firmware/lab3/board.toml: mps2-an385 with a firmware.bin for grading
extends = "mps2-an385"
outputs = ["bin"]
```

`run` takes one of two forms. `run = { qemu = ["qemu-system-arm", "-machine",
"NAME"] }` boots the image in QEMU with the serial console on standard
output. `run = { command = [...] }` runs any program, such as a flasher or
debug probe. Use `{elf}` for the executable and the extension of each
declared output as its placeholder. Without `run`, the board is build-only.
Easypp gives the runner private copies of the images under `.easypp-runtime/`.
They remain available until the command exits, even across a concurrent
rebuild or `easypp clean`. Easypp returns the command's exit code.

Each output can specify the format passed to `objcopy -O` and the extension
used for the file. The shorthands `"bin"` and `"hex"` select `binary` and
`ihex` respectively. You can mix both forms in the same list.

```toml
outputs = ["hex", { format = "binary", extension = "rom" }]
run = { command = ["my-emulator", "{rom}"] }
```

This produces `firmware.hex` and `firmware.rom` alongside `firmware.elf`.
The extension `elf` is reserved for the linker output. Use `format = "copy"`
when the linker already produces the desired bytes. Easypp only requires
`objcopy` if at least one output needs conversion.

`easypp info` lists the project's boards, target triples and image filenames
without requiring a board SDK. `easypp info --check` checks the boards' build
tools, startup configuration, linker scripts and explicit `.a` paths in
`ldflags`. For Clang it also compiles a small temporary object for the target
triple, so a host Clang without that backend fails the check. It skips host
compiler checks for firmware-only projects. `easypp info --board NAME` prints the resolved definition, including
inherited keys and which linker script and startup code apply, and checks
for the board's toolchain and runner. This check is independent of the build
profile, linkage, sanitizers, job count and discovery cache. Omit those options
when using `info --board`. Use `info --explain` separately to inspect header
providers for user-space targets.

See [the firmware ticker example](https://github.com/tcanabrava/easypp-examples/tree/main/embedded/arm/firmware-ticker/README.md) for
direct UART register access and a timer interrupt.

### Clang firmware and Game Boy Advance

By default, easypp prefixes GCC and binutils commands with `triple`.
Set `toolchain = "clang"` to pass the triple to Clang and Clang++ using
`--target`. By default this selects LLD and uses `llvm-objcopy` for
conversions. Put the desired LLVM `bin` directory first on `PATH` for both
`info` and `build`.

The [GBA tiles example](https://github.com/tcanabrava/easypp-examples/tree/main/embedded/arm/gba-tiles)
uses a custom board and a Python generator to convert an image into tile
data. To test it from the easypp checkout with the example catalog available,
run the following command. It fetches a pinned libgba revision, installs it
in a temporary directory, and builds a copy of the example. It requires Git,
CMake, LLVM with ARM support, LLD, Python 3 and Pillow. Set `GBA_LLVM` to
the LLVM installation prefix if it differs from `/usr`.

```sh
cargo test --locked --test cli gba_example_builds_with_installed_libgba -- --ignored
```

For example, with [libgba](https://github.com/tarcisiofischer/libgba)
installed under `/usr`, use the following board configuration.

```toml
# src/firmware/gba/board.toml
toolchain = "clang"
triple = "armv4t-none-unknown-eabi"
startup = "external"
linker_script = "/usr/lib/libgba/rt/gba_cart.ld"
cflags = ["-mthumb", "-mfpu=none", "-fhosted", "-idirafter", "/usr/include"]
ldflags = [
  "/usr/lib/liblibgba-rt.a",
  "/usr/lib/liblibgba-libc.a",
  "-lclang_rt.builtins",
]
outputs = [{ format = "binary", extension = "gba" }]
# Optional, if mGBA is installed
# run = { command = ["mgba", "{gba}"] }
```

For `-lclang_rt.builtins`, easypp asks the selected Clang for the target
archive. If the reported file is missing, the linker searches its library
paths. Install ARMv4T compiler-rt or provide a compatible runtime archive
directly in `ldflags`. Changes to direct archive paths trigger relinking.
If a generator uses libgba's `img2bytes`, put the tool on `PATH` and install
Python 3 and Pillow. The upstream CMake install omits the tool.

Easypp discovers the board's sources automatically. The board-wide
`-fhosted` flag gives C++ `main` the C linkage libgba's startup code expects.
Firmware linking still uses `-nostdlib`. To keep freestanding semantics,
omit `-fhosted` and declare `main` as `extern "C"` instead.

`easypp build --board gba` records the compiler arguments in
`compile_commands.json` and emits `build/firmware/gba/debug/firmware.gba`.
This is a raw binary. The runtime or a separate packaging tool must supply
any cartridge header data required by the device.

### LLVM-MOS

Use the full [LLVM-MOS SDK](https://github.com/llvm-mos/llvm-mos-sdk/releases)
and put its `bin` directory first on `PATH`. Its target configurations provide
platform headers, runtime libraries and linker scripts. The compiler alone
lacks these files.

```toml
# src/firmware/nes/board.toml
toolchain = "clang"
triple = "mos-nes-nrom"
startup = "driver"
outputs = [{ format = "copy", extension = "nes" }]
run = { command = ["Mesen", "{nes}"] }
```

The [6502 examples](https://github.com/tcanabrava/easypp-examples/tree/main/embedded/6502)
use the same linking mode for NES cartridges, Commodore 64 and Commander
X16 PRG files, and Atari 8-bit XEX files. Each linker produces the final
image directly. Easypp copies it to the declared extension.

Run the integration test from the easypp checkout with the example catalog
available. It downloads LLVM-MOS SDK v23.0.1 once and checks its SHA-256.
Set `MOS_TOOLCHAIN` to an installed SDK root to skip the download.

```sh
cargo test --locked --test cli examples_build_with_pinned_llvm_mos -- --ignored
```

## Linux kernel modules

Put a standalone module in `src/kernel-module/<name>.c`. For a module with
helper source files, put its C files and headers together in
`src/kernel-module/<name>/`. Exactly one C file in that folder must contain
`module_init`, `module_exit`, and `MODULE_LICENSE` calls. At the top level,
C files without all three calls are ignored. The folder or file stem
determines the module name. `easypp info` lists the discovered `.ko` files
without requiring kernel headers or running Make. Discovery and Kbuild
staging both respect [source exclusions](build.md#source-selection-and-compiler-flags)
for standalone modules, module directories and files inside them.
Use `easypp info --check`
to check for GNU Make and the running kernel's build tree. For a cross build,
use `easypp info --target TRIPLE --kernel-build DIR` to check the selected
tree and its target architecture. Specifying `--kernel-build` implies `--check`.

A [generator job](build.md#project-specific-generators) can target either
the standalone C file or the module directory. Both `build` and
`test --kernel-build` stage generated files for Kbuild. Generated C sources count
toward the module's single entry point and can include generated headers
relative to the component's output directory.

Run `easypp build` with `make` and the development headers for your running
kernel installed. easypp generates Kbuild inputs and delegates compilation to
the kernel build system. The output is
`build/kernel-module/<kernel-release>/<name>.ko`. User-space programs in the
same project still follow the usual layout.

To cross-build modules, pass `--target` and the configured target kernel's
build directory. The `aarch64`, `arm`, `riscv64` and `x86_64` architectures
are supported; their Kbuild `ARCH`, kernel image and QEMU board are listed in
[`targets.toml`](../crates/core/src/targets.toml). The examples use ARM64:

```sh
easypp build --target aarch64-linux-gnu --kernel-build /path/to/kernel-build
easypp test --target aarch64-linux-gnu --kernel-build /path/to/kernel-build
```

`--kernel-build` requires a module in `src/kernel-module`. Omit it when
selecting only user-space outputs with `--libs`, `--binaries` or `--tests`.

The kernel build tree must match the kernel you want to run, including its
generated configuration and symbol metadata. Keep the project and kernel build
paths to ASCII letters, digits, dots, underscores, plus signs, and hyphens so
Kbuild can use them in its Make and shell rules. For `test --kernel-build`, build
`arch/arm64/boot/Image` from that same tree. The kernel needs module loading
and unloading, initramfs support, and the PL011 serial console for QEMU's
`virt` machine. Any kernel drivers the modules need during the test must be
built into the image or supplied by another project module.

`test --kernel-build` uses the architecture's `qemu-system-*` emulator, `cpio`, and
the target's GCC (`<triple>-gcc`) and sysroot with static libc to make a small guest initramfs. It loads the project's
modules, unloads them in reverse order, and shuts the guest down. Use
`--timeout SECONDS` to override the default 120-second boot and test limit.
The command prints the location of the guest console log.
Pass `--program NAME` to build a statically linked `src/bin` program and run
it in the guest after loading the modules. Its exit status contributes to the
test result. See the [kernel dice example](https://github.com/tcanabrava/easypp-examples/tree/main/systems/linux/kernel-dice/README.md)
for a project with a kernel module, a C++ library, and a client.

## Cross-compiling for Windows with MXE

On Linux, point `MXE_ROOT` at a trusted [MXE checkout](https://mxe.cc/)
with its build prerequisites installed. Choose recipes for the exact target
in `easypp.conf`. Quote the target name so the dot stays part of the name.

```toml
[target."x86_64-w64-mingw32.static".packages]
mxe = ["zlib"]
```

```sh
export MXE_ROOT="$HOME/Projects/mxe"
easypp deps install --target x86_64-w64-mingw32.static
easypp build --release --target x86_64-w64-mingw32.static
```

The install step is optional. A build checks the target's `installed/`
markers and runs MXE's Makefile for missing recipes. A first build may
compile the entire MinGW toolchain. Projects using the same MXE checkout
share the resulting SDK, which survives `easypp clean`. Use
`--no-provision` to require existing packages. To use a prepared SDK
without running Make, put its `usr/bin` on PATH instead of setting
`MXE_ROOT`, or pass the target directory as `--sysroot`.

The MXE targets select their own GCC, G++ and pkg-config programs. Choose
`i686` or `x86_64` and the `.static` or `.shared` variant. The latter
requires distributing the relevant DLLs. Project libraries remain static.
Run the resulting `.exe` on Windows or with Wine. Qt and KDE code generation
remain unavailable for cross builds.

## Cross-compiling for Linux in QEMU

Use `--target TRIPLE` to cross-compile with Clang or the drivers selected
by `CC` and `CXX`. The compiler validates the target and ABI. For example,
Zig can build a Linux musl program with its bundled libc.

```sh
CC="zig cc" CXX="zig c++" easypp build --target aarch64-linux-musl
```

An explicit `--sysroot DIR` takes precedence. Otherwise easypp looks for
`/usr/<triple>`, asks the compiler for its sysroot, and checks its resource
directory for an SDK. It checks the `<triple>` and `sysroot` subdirectories
and the resource directory itself for a libc header and library directory.
If no SDK is found, easypp warns and lets the compiler supply its own
headers and libraries. If those are missing, install the target SDK or
pass `--sysroot DIR`.

For Linux, `run` and `test` use `qemu-<arch>` (for example
`qemu-riscv64`). Architectures whose QEMU name differs from the triple,
such as `i686` or `powerpc64le`, are mapped in
[`targets.toml`](../crates/core/src/targets.toml). When a sysroot is
available, easypp uses it for target `pkg-config` metadata and passes it
to QEMU as the guest loader prefix. Dynamically linked binaries need a
matching guest loader and libraries.

The examples below use ARM64. Install Clang, an ARM64 Linux GCC toolchain
and sysroot, and QEMU user-mode tools. On Arch Linux the additional packages are `aarch64-linux-gnu-gcc`
and `qemu-user`. Try the standard-library-only [C++ example](https://github.com/tcanabrava/easypp-examples/tree/main/systems/qemu/qemu-cpp):

```sh
easypp new --example systems/qemu/qemu-cpp
cd qemu-cpp
easypp info --check --target aarch64-linux-gnu
easypp build --target aarch64-linux-gnu
easypp run --target aarch64-linux-gnu
easypp test --target aarch64-linux-gnu
```

Native and target outputs and discovery databases are separate.
`easypp clean --target aarch64-linux-gnu` removes outputs for the
automatically detected SDK. If you built with an explicit sysroot, pass
the same `--sysroot DIR` to `clean`. Builds for other SDKs stay intact.
Debug cross builds use debug information with sanitizers disabled.

To package cross-built programs and libraries, set `DESTDIR` to an absolute
staging directory. This is required for `easypp install --target`.

```sh
DESTDIR="$PWD/package-root" easypp install --target aarch64-linux-gnu \
    --prefix /usr --release --linkage shared
```

In the checksum example, this puts the ARM64 executable and its shared
library in `package-root/usr/bin/` and `package-root/usr/lib/`, with headers
in `package-root/usr/include/checksum/`. To try the
staged executable on the build host with the default sysroot, run
`qemu-aarch64 -L /usr/aarch64-linux-gnu package-root/usr/bin/checksum`.
See the [package staging guide](build.md#package-staging).

This profile covers hosted Linux C and C++ programs, project libraries,
and SDK packages. Conan, CUDA, C++ modules, Qt/KDE
code generation, remote debugging, and cross-target CMake export remain
outside this profile.
