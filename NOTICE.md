# Credits and third-party notices

ReWiind is distributed under the [MIT license](LICENSE). Some files carry their own notices.

| Component | Source and terms |
| --- | --- |
| Runtime, standard library and UI | [Blood](https://github.com/anomalyco/blood) and its `ui` package, MIT license. Downloads include its license and [third-party notices](https://github.com/anomalyco/blood/blob/v0.0.20/THIRD-PARTY-NOTICES.md) in the `Blood` folder of the licenses. |
| PowerPC instruction table | [ppc750cl](https://github.com/encounter/ppc750cl) 0.3.3 by Luke Street and contributors, used under the [MIT license](blood/pkg/ppc/LICENSE-ppc750cl) |
| Object file layout | The [object](https://github.com/gimli-rs/object) crate, [MIT notice](blood/pkg/codegen/LICENSE-object) |
| Spatial display filter | AMD FidelityFX Super Resolution 1.0, with the MIT notice in [fsr1.blood](blood/pkg/shader/fsr1.blood) |
| Inter Medium | The Inter Project Authors, [SIL Open Font License 1.1](blood/pkg/letters/font/Inter-LICENSE.txt) |
| Disc access | [nod](https://github.com/encounter/nod) and its [MIT notice](crates/nod-ffi/LICENSE-nod). It brings the Rust packages in the [Cargo lockfile](Cargo.lock). |
| Compressed disc images | [bzip2](https://sourceware.org/bzip2/) (bzip2 license), liblzma from [XZ Utils](https://tukaani.org/xz/) (BSD Zero Clause License), [zlib](https://zlib.net/) (zlib license) and [Zstandard](https://github.com/facebook/zstd) (BSD license), built into the disc library. The browser version has only Zstandard. |
| Input and audio | [SDL3](https://github.com/libsdl-org/SDL), zlib license. The macOS and Windows apps include SDL3. Linux uses the system library. |
| Encrypted connections | [Mbed TLS](https://github.com/Mbed-TLS/mbedtls), used under the Apache License 2.0 and built into the desktop apps by the [TLS build script](scripts/libraries/tls.py) |
| Playing together | [libdatachannel](https://github.com/paullouisageneau/libdatachannel/tree/a4baabcb729bad013abf4770aa0863d17a014f4e) 0.25.1 and [libjuice](https://github.com/paullouisageneau/libjuice/tree/637a61398cd6461f9870dfefd0c21a6c545292e9), both under the Mozilla Public License 2.0, with [usrsctp](https://github.com/paullouisageneau/usrsctp/tree/b80710d09ae9e5921d32fa23d1f9db22fa851c83) (BSD 3-Clause License) and [plog](https://github.com/SergiusTheBest/plog/tree/94899e0b926ac1b0f4750bfbd495167b4a6ae9ef) (MIT License). The [build script](scripts/libraries/peers.py) fetches these exact sources and builds them unchanged into the desktop apps. |
| Windows game compiler | Selected tools and libraries from [LLVM-MinGW](https://github.com/mstorsjo/llvm-mingw). Both Windows downloads include the LLVM license in `toolchain/LICENSE.TXT` and MinGW-w64 notices under `toolchain/x86_64-w64-mingw32/share/mingw32/`. |
| Windows installer | [NSIS](https://nsis.sourceforge.io/License) with zlib compression, under the zlib/libpng license. |

The [Blood lockfile](blood/package.lock) and [Cargo lockfile](Cargo.lock) record the package versions used to build ReWiind. Each download includes license texts for the components it distributes. Those of the Rust packages and the compression libraries are in `Rust-dependencies.txt`.

## Web demo games

The [browser demo](docs/web-demo.md#sample-games) offers three independent GameCube games. Their licenses and runtime notices are available under **Credits** and in each sample disc.

| Game | Author and terms |
| --- | --- |
| [Crater Crackdown 1.2](https://github.com/nxs8739/crater-crackdown/releases/tag/v1.2) | BEANZ, [MIT](https://github.com/nxs8739/crater-crackdown/blob/v1.2/LICENSE) |
| [Mazethingie 1.1](https://github.com/joyrider3774/mazethingie_embedded/releases/tag/v1.1) | Willems Davy, [MIT](https://github.com/joyrider3774/mazethingie_embedded/blob/v1.1/LICENSE) |
| [Triangle Transmission](https://github.com/bobjrsenior/Triangle_Transmission/tree/5707774829def811b99135ad316de625e4baebaf) | bobjrsenior, [The Unlicense](https://github.com/bobjrsenior/Triangle_Transmission/blob/5707774829def811b99135ad316de625e4baebaf/LICENSE). This build replaces the graphics example with [ReWiind’s renderer](web/demo/samples/triangle.c) and adjusts player placement and hit detection. |

The [site builder](scripts/web/samples.py) includes the [runtime notices compiled by the Crater Crackdown project](https://github.com/nxs8739/crater-crackdown/blob/f78945158eef854149a955dca8e2e9535b21e962/THIRD_PARTY_LICENSES.md) for libogc, Newlib and the other linked libraries.

## Project sources

The Blood implementation grew out of the project's Rust implementation. Hardware references included Yet Another Gamecube Documentation, WiiBrew and the GameCube DSP User's Manual.

The README shows the [screen renderer](blood/pkg/screens_shots/main.blood) with fictional library entries. Game banners and sound from disc images are read at runtime. They are not part of the examples.

Please keep contributions reproducible with synthetic inputs. Leave out commercial game data, translated game code, console software, encryption keys, proprietary SDK files and excerpts from other emulators.
