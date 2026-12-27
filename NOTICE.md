# Credits and third-party notices

ReWiind is distributed under the [MIT license](LICENSE). Some files carry their own notices.

| Component | Source and terms |
| --- | --- |
| PowerPC instruction table | [ppc750cl](https://github.com/encounter/ppc750cl) 0.3.3 by Luke Street and contributors, used under the [MIT license](blood/pkg/ppc/LICENSE-ppc750cl) |
| H.264 decoding | [rust_h264](https://github.com/roticv/rust_h264) 0.6.1 by roticv, used under the [MIT license](blood/pkg/cafe/movie/h264/LICENSE-rust_h264) |
| Object file layout | The [object](https://github.com/gimli-rs/object) crate, [MIT notice](blood/pkg/codegen/LICENSE-object) |
| Spatial display filter | AMD FidelityFX Super Resolution 1.0, with the MIT notice in [fsr1.blood](blood/pkg/shader/fsr1.blood) |
| Inter Medium | The Inter Project Authors, [SIL Open Font License 1.1](blood/pkg/letters/font/Inter-LICENSE.txt) |
| Hack Regular | Source Foundry Authors, with Bitstream Vera Sans Mono and DejaVu. [MIT and Bitstream Vera licenses](blood/pkg/cafe/platform/Hack-LICENSE.txt). It stands in for the Wii U system font |

The [Blood lockfile](blood/package.lock) and [Cargo lockfile](Cargo.lock) list the packages fetched for the build. SDL3 comes from the host system. The [TLS build script](scripts/build-tls.py) fetches mbedTLS separately. These dependencies have their own licenses.

## Project sources

The Blood implementation grew out of the project's Rust implementation. Hardware references included Yet Another Gamecube Documentation, WiiBrew and the GameCube DSP User's Manual.

The README shows the [screen renderer](blood/pkg/screens_shots/main.blood) with fictional library entries. Game banners and sound from disc images are read at runtime. They are not part of the examples.

Please keep contributions reproducible with synthetic inputs. Leave out commercial game data, translated game code, console software, encryption keys, proprietary SDK files and excerpts from other emulators.
