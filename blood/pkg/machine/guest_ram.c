// The view of the whole guest address space that Play loads read (spec 05 section 5), over RAM that the
// machine already has. `guest_ram.blood` says what a view shows.
//
// macOS maps the pages of any memory a second time. Linux does so only for memory that was made to be
// shared, so there the RAM's pages are replaced by such pages, with the same bytes at the same address.

#if defined(__linux__)
#define _GNU_SOURCE
#endif

#include <stddef.h>
#include <stdint.h>

uint64_t alchemii_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes);
uint64_t alchemii_guest_view_page(void);
uint64_t alchemii_guest_view_empty(void);
void alchemii_guest_view_close(uint64_t view);

#if defined(__APPLE__) || defined(__linux__)

#if defined(__APPLE__)
#include <mach/mach.h>
#include <mach/mach_vm.h>
#endif
#include <pthread.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define SPACE ((uint64_t)1 << 32)
// The pattern in host memory, shown again and again over a view. A load at the last guest address
// may read past 4 GiB, so a view has one more of it.
#define TILE ((uint64_t)16 << 20)
#define PATTERN 0xe1

static uint64_t tile_address;
static uint64_t empty_view;
static pthread_once_t made = PTHREAD_ONCE_INIT;

#if defined(__APPLE__)

// Lets `show` be called for the memory at `from`.
static int share(uint8_t *from, uint64_t bytes) {
    (void)from;
    (void)bytes;
    return 1;
}

// Shows `bytes` of the memory at `from` at `at` too. Without a copy both have the same pages.
static int show(uint64_t at, uint64_t from, uint64_t bytes, int protection) {
    mach_vm_address_t place = at;
    vm_prot_t current = 0, most = 0;
    if (mach_vm_remap(mach_task_self(), &place, bytes, 0, VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE, mach_task_self(),
                      from, 0, &current, &most, VM_INHERIT_NONE) != KERN_SUCCESS) {
        return 0;
    }
    return mprotect((void *)(uintptr_t)at, bytes, protection) == 0;
}

#else

// Puts shared pages with the same bytes in place of those at `from`. `free` takes them like its own.
static int share(uint8_t *from, uint64_t bytes) {
    static const uint8_t zeros[4096];
    if (bytes == 0) return 1;
    uint8_t *pages = mmap(NULL, bytes, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (pages == MAP_FAILED) return 0;
    // New pages are zeros, and take no memory until something is written to them.
    for (uint64_t at = 0; at < bytes; at += sizeof(zeros)) {
        if (memcmp(from + at, zeros, sizeof(zeros)) != 0) memcpy(pages + at, from + at, sizeof(zeros));
    }
    if (mremap(pages, bytes, bytes, MREMAP_MAYMOVE | MREMAP_FIXED, from) == MAP_FAILED) {
        munmap(pages, bytes);
        return 0;
    }
    return 1;
}

// As above. Of shared memory, `mremap` makes a second mapping when the old size is given as 0.
static int show(uint64_t at, uint64_t from, uint64_t bytes, int protection) {
    if (bytes == 0) return 1;
    void *place = (void *)(uintptr_t)at;
    if (mremap((void *)(uintptr_t)from, 0, bytes, MREMAP_MAYMOVE | MREMAP_FIXED, place) == MAP_FAILED) return 0;
    return mprotect(place, bytes, protection) == 0;
}

#endif

// Addresses that read as the pattern everywhere, and cannot be written.
static uint64_t blank(void) {
    void *start = mmap(NULL, SPACE + TILE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (start == MAP_FAILED) return 0;
    uint64_t view = (uint64_t)(uintptr_t)start;
    for (uint64_t at = 0; at < SPACE + TILE; at += TILE) {
        if (!show(view + at, tile_address, TILE, PROT_READ)) {
            munmap(start, SPACE + TILE);
            return 0;
        }
    }
    return view;
}

static void make(void) {
    void *tile = mmap(NULL, TILE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (tile == MAP_FAILED) return;
    memset(tile, PATTERN, TILE);
    tile_address = (uint64_t)(uintptr_t)tile;
    empty_view = blank();
}

// The size of the pages that `open` needs the RAM to start on.
uint64_t alchemii_guest_view_page(void) { return (uint64_t)sysconf(_SC_PAGESIZE); }

// The view without RAM. All machines share it, and it stays.
uint64_t alchemii_guest_view_empty(void) {
    pthread_once(&made, make);
    return empty_view;
}

uint64_t alchemii_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes) {
    const struct {
        uint64_t at;
        uint8_t *from;
        uint64_t bytes;
    } banks[4] = {
        {0x80000000, mem1, mem1_bytes}, {0x90000000, mem2, mem2_bytes},
        {0xc0000000, mem1, mem1_bytes}, {0xd0000000, mem2, mem2_bytes},
    };
    uint64_t page = alchemii_guest_view_page() - 1;
    for (int i = 0; i < 4; i++) {
        // A page that a bank shares with something else would show that too.
        if (((uint64_t)(uintptr_t)banks[i].from | banks[i].bytes) & page) return 0;
    }
    if (alchemii_guest_view_empty() == 0) return 0;
    if (!share(mem1, mem1_bytes) || !share(mem2, mem2_bytes)) return 0;
    uint64_t view = blank();
    if (view == 0) return 0;
    for (int i = 0; i < 4; i++) {
        uint64_t from = (uint64_t)(uintptr_t)banks[i].from;
        if (!show(view + banks[i].at, from, banks[i].bytes, PROT_READ | PROT_WRITE)) {
            alchemii_guest_view_close(view);
            return 0;
        }
    }
    return view;
}

void alchemii_guest_view_close(uint64_t view) { munmap((void *)(uintptr_t)view, SPACE + TILE); }

#else

uint64_t alchemii_guest_view_page(void) { return 1; }
uint64_t alchemii_guest_view_empty(void) { return 0; }
uint64_t alchemii_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes) {
    (void)mem1;
    (void)mem1_bytes;
    (void)mem2;
    (void)mem2_bytes;
    return 0;
}
void alchemii_guest_view_close(uint64_t view) { (void)view; }

#endif
