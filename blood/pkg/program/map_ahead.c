// Maps the pages of a loaded library before the game gets to them. A fault on a page of code stops the thread that
// runs it. `desktop.read_build` reads the file meanwhile, faster than faults would, but that alone leaves the faults,
// and file systems with a cache of their own copy each page again in them.
#if defined(__linux__)
#define _GNU_SOURCE
#include <link.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <sys/mman.h>
#include <unistd.h>

#ifndef MADV_POPULATE_READ
#define MADV_POPULATE_READ 22 // Linux 5.14
#endif

// Small, as another thread that maps or protects memory waits for a piece.
enum { PIECE = 1 << 20, PARTS = 8 };

static struct { uintptr_t inside; uint64_t budget; int count; struct { uintptr_t from, to; } parts[PARTS]; } library;

/// Notes the parts of the library around `inside` that are only read: its code, and its constants.
static int find(struct dl_phdr_info *object, size_t size, void *page) {
    (void)size;
    int count = 0, here = 0;
    for (int i = 0; i < object->dlpi_phnum; i++) {
        const ElfW(Phdr) *part = &object->dlpi_phdr[i];
        if (part->p_type != PT_LOAD) continue;
        uintptr_t from = object->dlpi_addr + part->p_vaddr, to = from + part->p_memsz;
        here |= library.inside >= from && library.inside < to;
        if (part->p_flags & PF_W || count == PARTS) continue;
        library.parts[count].from = from & -*(uintptr_t *)page;
        library.parts[count++].to = to;
    }
    library.count = here ? count : 0;
    return here;
}

static void *map_parts(void *unused) {
    for (int code = 1; code >= 0; code--) // The code is the last such part, and the most urgent one.
        for (int i = code ? library.count - 1 : 0; i < (code ? library.count : library.count - 1); i++)
            for (uintptr_t at = library.parts[i].from; at < library.parts[i].to; at += PIECE) {
                uint64_t left = library.parts[i].to - at, length = left < PIECE ? left : PIECE;
                if (length > library.budget || madvise((void *)at, length, MADV_POPULATE_READ)) return unused;
                library.budget -= length;
            }
    return unused;
}

/// Starts it for the library that `inside` lies in, for `budget` bytes at most. A kernel that cannot ends it at once.
/// Call it once. The thread ends by itself or with the process, as the library stays loaded.
void alchemii_alchemii_map_ahead(uint64_t inside, uint64_t budget) {
    uintptr_t page = (uintptr_t)sysconf(_SC_PAGESIZE);
    library.inside = inside;
    library.budget = budget;
    if (!dl_iterate_phdr(find, &page) || !library.count) return;
    pthread_t thread;
    sigset_t all, before;
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    if (!pthread_create(&thread, 0, map_parts, 0)) pthread_detach(thread);
    pthread_sigmask(SIG_SETMASK, &before, 0);
}
#else
#include <stdint.h>
void alchemii_alchemii_map_ahead(uint64_t inside, uint64_t budget) { (void)inside; (void)budget; }
#endif
