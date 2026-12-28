# Credits and third-party notices

ReWiind is distributed under the [MIT license](LICENSE). Some files carry their own notices.

| Component | Source and terms |
| --- | --- |
| PowerPC instruction table | [ppc750cl](https://github.com/encounter/ppc750cl) 0.3.3 by Luke Street and contributors, used under the [MIT license](blood/pkg/ppc/LICENSE-ppc750cl) |
| H.264 decoding | [rust_h264](https://github.com/roticv/rust_h264) 0.6.1 by roticv, used under the [MIT license](blood/pkg/cafe/movie/h264/LICENSE-rust_h264) |
| Object file layout | The [object](https://github.com/gimli-rs/object) crate, [MIT notice](blood/pkg/codegen/LICENSE-object) |
| Spatial display filter | AMD FidelityFX Super Resolution 1.0, with the MIT notice in [fsr1.blood](blood/pkg/shader/fsr1.blood) |
| Inter Medium | The Inter Project Authors, [SIL Open Font License 1.1](blood/pkg/letters/font/Inter-LICENSE.txt) |
| Rewiind Shared, from Hack Regular with [button symbols added](scripts/cafe/font.py) | Source Foundry Authors, with Bitstream Vera Sans Mono and DejaVu. [MIT and Bitstream Vera licenses](blood/pkg/cafe/platform/Hack-LICENSE.txt). It stands in for the Wii U system font |
| Disc access | [nod](https://github.com/encounter/nod) and its [MIT notice](crates/nod-ffi/LICENSE-nod) |
| Input and audio | [SDL3](https://github.com/libsdl-org/SDL), zlib license. The macOS and Windows apps include SDL3. Linux uses the system library. |
| Phone controller server | [Mbed TLS](https://github.com/Mbed-TLS/mbedtls), built into the macOS and Linux apps by the [TLS build script](scripts/build-tls.py) |
| Windows game compiler | Selected tools and libraries from [LLVM-MinGW](https://github.com/mstorsjo/llvm-mingw). The Windows ZIP includes the LLVM license in `toolchain/LICENSE.TXT` and MinGW-w64 notices under `toolchain/x86_64-w64-mingw32/share/mingw32/`. |

The [Blood lockfile](blood/package.lock) and [Cargo lockfile](Cargo.lock) record the package versions used to build ReWiind. Each download includes license texts for the components it distributes.

## Project sources

The Blood implementation grew out of the project's Rust implementation. Hardware references included Yet Another Gamecube Documentation, WiiBrew and the GameCube DSP User's Manual.

The README shows the [screen renderer](blood/pkg/screens_shots/main.blood) with fictional library entries. Game banners and sound from disc images are read at runtime. They are not part of the examples.

Please keep contributions reproducible with synthetic inputs. Leave out commercial game data, translated game code, console software, encryption keys, proprietary SDK files and excerpts from other emulators.
