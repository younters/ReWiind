# Wii U in Blood

This branch ports the Porpoise Café interpreter to ReWiind's PowerPC engine. It can inspect Wii U modules and run small, headless RPX programs. The Wii U command is independent of the GameCube and Wii storage, UI and recompiler.

## Build and run

Follow the [build guide](build.md) for the complete CLI. Substitute a path to your own unencrypted title or module.

```sh
./target/rewiind wii-u inspect "/path/to/title.wua" --verify-archive
./target/rewiind wii-u run "/path/to/extracted" --rpx Test.rpx --max-cycles 50000
./target/rewiind wii-u run "/path/to/Test.rpx"
```

For just the interpreter, put Blood 0.0.20 on PATH and run these commands from the repository root. This executable uses Blood's standard library and the existing PowerPC package. It needs neither SDL nor a Porpoise checkout.

```sh
mkdir -p target
(cd blood && blood build cafe.main --release -o ../target/wii-u)
./target/wii-u inspect "/path/to/Test.rpx"
```

Both commands write one JSON object on success. Execution reports the stop reason, PC and cycle count. A return or exit gives the signed guest status and succeeds on the host. Faults and cycle limits give a nonzero host exit status. Input and link errors go to stderr. Inspection checks the object structure and section checksums and lists the referenced libraries found alongside the program. Linking happens at run time.

| Option | Behavior |
| --- | --- |
| `--title-id HEX` | Select a base title by its 16 hexadecimal digits in a collection. |
| `--update-version N` | Select a matching decimal update version. Use `none` to disable updates. The default selects the newest matching version newer than the base. |
| `--rpx NAME` | Select a basename in the effective code directory and override the launch arguments from cos.xml. |
| `--verify-archive` | During inspection, verify the WUA SHA-256 and read every data block. Normal reads decompress only the blocks needed. |
| `--application` | During execution, initialize the application quantization registers and use a writable thread record. Application scheduling remains incomplete. |
| `--max-cycles N` | Limit execution to N steps. The default is 10,000,000. |

## Scope

- The loader reads loose RPX and RPL files, extracted code directories, title collections and ZArchive v1 WUA files. It handles raw and Zstandard blocks, zlib sections, base and update code overlays, and a bounded subset of UTF-8 app.xml and cos.xml. It rejects unsupported XML constructs including DTDs.
- The linker loads the RPX and its referenced RPLs, places code and data, resolves exports and applies supported PowerPC RELA fields, REL24 and REL14 branches. It runs RPL initializers in dependency order and supports RPX preinitialization and main-thread TLS. A missing function faults when called. Missing required data and unsupported relocations stop linking.
- The interpreter uses the Espresso user-mode profile, effective address permissions, reservation tracking, guest arguments, a stack and a subset of coreinit services. These include the default heap, memory operations, timers, dynamic lookup, atomics, and single-thread synchronization. A blocking wait stops with `thread_wait`. There is no graphics or audio output.
- Full Porpoise parity is still open. Remaining work includes far-branch relays, additional import and relocation cases, application scheduling and callbacks, filesystem and save mounts, devices, networking, audio, GX2, and matching diagnostics and reports. Commercial game compatibility and the Wii U recompiler are outside the current implementation.

## Checks

The default checks generate synthetic modules and archives in a temporary directory. They need no game, firmware or keys.

```sh
(cd blood && blood test cafe)
python3 scripts/cafe/check.py
python3 scripts/cafe/check.py --exe target/rewiind
```

For differential testing, set `PORPOISE` to an existing local Git checkout containing revision `b4344458d91c836fde31f60924d27749e758623a`. The default is a sibling directory named `Porpoise`. The reference harness needs Cargo, Git and tar. It extracts a disposable tree under `target/cafe-reference` and leaves the source checkout alone.

```sh
python3 scripts/cafe/reference.py
python3 scripts/cafe/check.py --compare
```

The harness runs the Café library suite twice. The first build uses the original implementation. The hybrid build uses Blood for CPU reset, interpreter steps and scalar relocation fields. It also checks accepted module headers and decoded archive blocks against Blood. The reference host still supplies the rest of the loader, memory, process and service implementations. Some unit tests call Rust internals directly. Passing this suite alone cannot demonstrate standalone parity.

The separate `--compare` checks run synthetic programs in the standalone executable and both reference builds. They compare stop reasons, cycles, guest status, PC and fault kind on loose modules, plus guest results for archived and extracted titles.
