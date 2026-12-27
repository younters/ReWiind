// Memory for machine code, as the system gives it out. Linux changes the protection of pages around
// each write. macOS has pages (MAP_JIT) that each thread can either write or run, never both.

#include <stddef.h>
#include <stdint.h>

#if !defined(__wasm__) && !defined(_WIN32)
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#endif

#if defined(__APPLE__)
#include <libkern/OSCacheControl.h>
#include <pthread.h>
#endif

uint64_t rewiind_jit_address(const void *items, size_t count) {
    (void)count;
    return (uint64_t)(uintptr_t)items;
}

#if defined(__wasm__) || defined(_WIN32)

// A module cannot add code to itself, so there are no blocks: every request is refused.
uint64_t rewiind_jit_page_bytes(void) { return 16384; }
uint64_t rewiind_jit_map(uint64_t bytes, int32_t reserve) { (void)bytes; (void)reserve; return 0; }
void rewiind_jit_unmap(uint64_t start, uint64_t bytes) { (void)start; (void)bytes; }
int32_t rewiind_jit_close(uint64_t start, uint64_t bytes) { (void)start; (void)bytes; return 1; }
int32_t rewiind_jit_write(uint64_t pages, uint64_t page_bytes, uint64_t at, const uint32_t *words, size_t count) {
    (void)pages; (void)page_bytes; (void)at; (void)words; (void)count;
    return 1;
}

#else

uint64_t rewiind_jit_page_bytes(void) {
    long size = sysconf(_SC_PAGESIZE);
    return size > 0 && (size & (size - 1)) == 0 ? (uint64_t)size : 16384;
}

// 0 if the system refuses. A reservation takes no memory until it is written.
uint64_t rewiind_jit_map(uint64_t bytes, int32_t reserve) {
#if defined(__APPLE__)
    (void)reserve;
    int protection = PROT_READ | PROT_WRITE | PROT_EXEC;
    int flags = MAP_PRIVATE | MAP_ANON | MAP_JIT;
#else
    int protection = reserve ? PROT_NONE : PROT_READ | PROT_WRITE;
    int flags = MAP_PRIVATE | MAP_ANONYMOUS | (reserve ? MAP_NORESERVE : 0);
#endif
    void *start = mmap(NULL, bytes, protection, flags, -1, 0);
    return start == MAP_FAILED ? 0 : (uint64_t)(uintptr_t)start;
}

void rewiind_jit_unmap(uint64_t start, uint64_t bytes) { munmap((void *)(uintptr_t)start, bytes); }

// Makes pages without code ready to run. No page stays writable outside `rewiind_jit_write`.
int32_t rewiind_jit_close(uint64_t start, uint64_t bytes) {
#if defined(__APPLE__)
    (void)start;
    (void)bytes;
    return 0;
#else
    return mprotect((void *)(uintptr_t)start, bytes, PROT_READ | PROT_EXEC);
#endif
}

// Writes code inside the given pages: 0 if it can run, 1 if the pages could not be opened, 2 if they
// could not be closed again.
int32_t rewiind_jit_write(uint64_t pages, uint64_t page_bytes, uint64_t at, const uint32_t *words, size_t count) {
    char *start = (char *)(uintptr_t)at;
    size_t bytes = count * sizeof *words;
#if defined(__APPLE__)
    (void)pages;
    (void)page_bytes;
    pthread_jit_write_protect_np(0);
    memcpy(start, words, bytes);
    pthread_jit_write_protect_np(1);
    sys_icache_invalidate(start, bytes);
#else
    void *first = (void *)(uintptr_t)pages;
    if (mprotect(first, page_bytes, PROT_READ | PROT_WRITE) != 0) return 1;
    memcpy(start, words, bytes);
    __builtin___clear_cache(start, start + bytes);
    if (mprotect(first, page_bytes, PROT_READ | PROT_EXEC) != 0) return 2;
#endif
    return 0;
}

#endif
