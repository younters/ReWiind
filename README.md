<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/brand/rewiind-dark.svg">
  <img src="docs/brand/rewiind.svg" alt="ReWiind" width="360">
</picture>

# Rust archive

This branch preserves the earlier Rust implementation of ReWiind. Development continues on [main](https://github.com/younters/ReWiind), which uses Blood.

The Rust version translates PowerPC code from GameCube and Wii disc images. It can run games in a desktop window, without a window for testing, or in a browser through WebAssembly. It requires your own game files.

## Build and run

Use a recent stable Rust toolchain, Clang, CMake and the development libraries for your platform. On macOS, install the Xcode command line tools. Linux builds also need ALSA and window system development headers.

```sh
cargo build --locked --release -p rewiind
./target/release/rewiind home
```

To check the workspace or run the CPU, disc and graphics tests, use these commands.

```sh
cargo check --locked --workspace --all-targets
cargo test --locked -p rewiind-ppc -p rewiind-disc -p rewiind-gpu --lib
```

## Source

The [CLI](crates/cli) builds games and manages the library. The [runtime](crates/runtime) handles execution and console devices. The [graphics tests](crates/gpu/src/null_hashes.rs) use synthetic streams in [the reference set](tests/graphics/reference/v1). The [WebAssembly interface](docs/wasm-host-abi.md) describes the calls between a module and its host.

This snapshot omits private development notes, benchmark runs and machine-specific setup. Some comments refer to the original design notes by number.

ReWiind is independent of Nintendo. The project uses the [MIT license](LICENSE). The AMD FidelityFX Super Resolution 1.0 port includes AMD's MIT notice in [the shader](crates/shader/src/fsr1.rs) and [the test implementation](crates/gpu/tests/support/fsr1.rs).
