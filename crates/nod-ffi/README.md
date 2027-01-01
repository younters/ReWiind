# ReWiind disc reader

This crate lets [the Blood disc package](../../blood/pkg/disc) call the Rust `nod` library through a C interface. It reads disc images, Wii partitions and WAD contents. Blood checks the WAD structure and hashes.

The [desktop build](../../docs/build.md) and [browser runtime build](../../docs/web.md) compile the adapter automatically. To build just the static library, run one of these commands from the repository root.

```sh
cargo build --locked --release -p rewiind-nod-ffi
cargo build --locked --release -p rewiind-nod-ffi --target wasm32-unknown-unknown
```

The output is `librewiind_nod_ffi.a` in the selected target’s release directory.

## Calling the adapter

- Keep functions named `rewiind_nodffi_*` in sync with [their Blood declarations](../../blood/pkg/disc/nod.blood).
- Status codes are 0 for success, 1 for an error and 2 for a Rust panic. An open call returns a handle or 0 on failure. Read `error_kind` and `error_copy` on the same thread before the next call.
- Use each handle on one thread at a time. After `keep` assigns an image to a group, closing the group closes the image. A zero-length buffer may be null.
- Keys stay inside the reader. The adapter exposes no function that returns them.

## WebAssembly

`open_page` uses `rewiind_page_read` and `rewiind_page_size` to read from the host. The WebAssembly build uses Blood’s `blood_alloc`, so it must link with the Blood runtime. A Rust panic traps the module.

The browser build reads ISO, GCM, CISO and WBFS images, WAD files, and RVZ with Zstandard compression. It leaves out the bzip2, LZMA and zlib libraries, so it can’t read GCZ or other RVZ compression. A desktop host can provide decoded bytes instead.
