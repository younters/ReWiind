# alchemii-nod-ffi

A C ABI over the `nod` disc reader, for `blood/pkg/disc`. It opens the images, reads and decrypts Wii
partitions, and decrypts the contents of WADs. The common keys stay inside nod and title keys inside
this library: no function returns either. Blood checks the structure and the hashes of WADs.

    cargo build --release -p alchemii-nod-ffi [--target wasm32-unknown-unknown]

makes `libalchemii_nod_ffi.a`.

## Conventions

- Names start with `alchemii_nodffi_`. `blood/pkg/disc/nod.blood` declares them; change both together.
- Functions with a status return 0, 1 for an error or 2 for a panic, and those that open an image
  return its handle, or 0. `error_kind` and `error_copy` then tell the error, on the same thread and
  before the next call. The texts are those the Rust disc crate shows.
- A handle belongs to one thread at a time. `keep` gives it to a group, and closing the group closes
  its images. Zero-length buffers may be null.
- `open_page` is only there for WebAssembly. It reads with `alchemii_page_read` and
  `alchemii_page_size`, which the page supplies.
- For WebAssembly nod has no compression, and WIA and RVZ trap, as nod reads the clock for each of
  their blocks. The Rust web build has the same limits. Any panic traps there.
- For WebAssembly Rust allocates with Blood's `blood_alloc`, so the library links only into Blood.
