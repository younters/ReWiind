// The page's functions under the module name that web/compile-worker.mjs gives them, and the buffer that it fills.

#include <stddef.h>
#include <stdint.h>

#ifdef __wasm__

#define IMPORT(name) __attribute__((import_module("rewiind"), import_name(#name)))

IMPORT(file_size) int64_t page_file_size(int32_t file);
IMPORT(read_file) int32_t page_read_file(int32_t file, uint64_t offset, uint8_t *output, uint32_t length);
IMPORT(send) int32_t page_send(uint32_t kind, const uint8_t *data, uint32_t length);

int64_t rewiind_compiler_size(int32_t file) { return page_file_size(file); }
int32_t rewiind_compiler_read(int32_t file, uint64_t offset, uint8_t *output, size_t length) {
    return page_read_file(file, offset, output, length);
}
int32_t rewiind_compiler_send(uint32_t kind, const uint8_t *data, size_t length) { return page_send(kind, data, length); }

// nod reads the disc through these two (crates/nod-ffi).
int32_t rewiind_page_read(uint64_t file, uint64_t offset, uint8_t *output, size_t length) {
    int64_t size = page_file_size((int32_t)file);
    if (size < 0) return 2;
    if (offset > (uint64_t)size || length > (uint64_t)size - offset) return 1;
    return page_read_file((int32_t)file, offset, output, length) == 0 ? 0 : 2;
}
int32_t rewiind_page_size(uint64_t file, uint64_t *size) {
    int64_t found = page_file_size((int32_t)file);
    if (found < 0) return 2;
    *size = (uint64_t)found;
    return 0;
}

#endif
