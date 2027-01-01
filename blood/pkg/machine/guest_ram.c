// The view of the whole guest address space that Play loads read (spec 05 section 5), over RAM that the
// machine already has. `guest_ram.blood` says what a view shows.
//
// macOS maps the pages of any memory a second time. Linux does so only for memory that was made to be
// shared, so there the RAM's pages are replaced by such pages, with the same bytes at the same address.
// Windows can do neither, so there the RAM is in shared memory from the start.

#if defined(__linux__)
#define _GNU_SOURCE
#endif

#include <stddef.h>
#include <stdint.h>

uint64_t rewiind_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes);
uint64_t rewiind_guest_view_page(void);
uint64_t rewiind_guest_view_empty(void);
void rewiind_guest_view_close(uint64_t view);

#define SPACE ((uint64_t)1 << 32)
// The pattern in host memory, shown again and again over a view. A load at the last guest address
// may read past 4 GiB, so a view has one more of it.
#define TILE ((uint64_t)16 << 20)
#define PATTERN_BYTE 0xe1

#if defined(__APPLE__) || defined(__linux__)

#if defined(__APPLE__)
#include <mach/mach.h>
#include <mach/mach_vm.h>
#endif
#include <pthread.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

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
    memset(tile, PATTERN_BYTE, TILE);
    tile_address = (uint64_t)(uintptr_t)tile;
    empty_view = blank();
}

// The size of the pages that `open` needs the RAM to start on.
uint64_t rewiind_guest_view_page(void) { return (uint64_t)sysconf(_SC_PAGESIZE); }

// The view without RAM. All machines share it, and it stays.
uint64_t rewiind_guest_view_empty(void) {
    pthread_once(&made, make);
    return empty_view;
}

uint64_t rewiind_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes) {
    const struct {
        uint64_t at;
        uint8_t *from;
        uint64_t bytes;
    } banks[4] = {
        {0x80000000, mem1, mem1_bytes}, {0x90000000, mem2, mem2_bytes},
        {0xc0000000, mem1, mem1_bytes}, {0xd0000000, mem2, mem2_bytes},
    };
    uint64_t page = rewiind_guest_view_page() - 1;
    for (int i = 0; i < 4; i++) {
        // A page that a bank shares with something else would show that too.
        if (((uint64_t)(uintptr_t)banks[i].from | banks[i].bytes) & page) return 0;
    }
    if (rewiind_guest_view_empty() == 0) return 0;
    if (!share(mem1, mem1_bytes) || !share(mem2, mem2_bytes)) return 0;
    uint64_t view = blank();
    if (view == 0) return 0;
    for (int i = 0; i < 4; i++) {
        uint64_t from = (uint64_t)(uintptr_t)banks[i].from;
        if (!show(view + banks[i].at, from, banks[i].bytes, PROT_READ | PROT_WRITE)) {
            rewiind_guest_view_close(view);
            return 0;
        }
    }
    return view;
}

void rewiind_guest_view_close(uint64_t view) { munmap((void *)(uintptr_t)view, SPACE + TILE); }

#elif defined(_WIN32)

// Needs Windows 10 version 1803, for the calls that replace a part of a reservation by a view. Both are looked up, so
// that the program starts on an older one, where only Wii titles are refused.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <string.h>

// Views start on multiples of this, in the section too.
#define GRAIN ((uint64_t)1 << 16)

// Windows shows only the pages of a section twice, and private memory cannot become one. So the largest blocks of the
// program's allocator are sections. These two functions take the place of the C library's in a program that links them.
// In front of each block is where its memory from the heap starts, or null if it is a section, which starts with a `Head`.
#define LARGE TILE
#define LEAD 64
typedef struct { HANDLE section; } Head;

// Names of our own, as the C library's header declares those two as imports.
void *rewiind_block_new(size_t bytes, size_t alignment) __asm__("_aligned_malloc");
void rewiind_block_free(void *block) __asm__("_aligned_free");

void *rewiind_block_new(size_t bytes, size_t alignment) {
    if (bytes >= LARGE && bytes <= SIZE_MAX - LEAD && alignment <= LEAD) {
        uint64_t whole = (uint64_t)bytes + LEAD;
        HANDLE section = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, (DWORD)(whole >> 32), (DWORD)whole, NULL);
        Head *head = section == NULL ? NULL : MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, 0);
        if (head != NULL) {
            // The bytes in front of the block are zeros, as the section is new.
            head->section = section;
            return (uint8_t *)head + LEAD;
        }
        if (section != NULL) CloseHandle(section);
    }
    if (alignment < sizeof(void *)) alignment = sizeof(void *);
    size_t more = alignment - 1 + sizeof(void *);
    if ((alignment & (alignment - 1)) != 0 || bytes > SIZE_MAX - more) return NULL;
    void *memory = HeapAlloc(GetProcessHeap(), 0, bytes + more);
    if (memory == NULL) return NULL;
    void **block = (void **)(((uintptr_t)memory + more) & ~(uintptr_t)(alignment - 1));
    block[-1] = memory;
    return block;
}

void rewiind_block_free(void *block) {
    if (block == NULL) return;
    void *memory = ((void **)block)[-1];
    if (memory != NULL) {
        HeapFree(GetProcessHeap(), 0, memory);
        return;
    }
    Head *head = (Head *)((uint8_t *)block - LEAD);
    HANDLE section = head->section;
    UnmapViewOfFile(head);
    CloseHandle(section);
}

// The section that `memory`, a part of an allocated block, lies in, or null if it is from the heap: that is private memory.
static const Head *section_of(const void *memory) {
    MEMORY_BASIC_INFORMATION found;
    if (VirtualQuery(memory, &found, sizeof found) == 0 || found.Type != MEM_MAPPED) return NULL;
    return found.AllocationBase;
}

static PVOID(WINAPI *reserve)(HANDLE, PVOID, SIZE_T, ULONG, ULONG, MEM_EXTENDED_PARAMETER *, ULONG);
static PVOID(WINAPI *map)(HANDLE, HANDLE, PVOID, ULONG64, SIZE_T, ULONG, ULONG, MEM_EXTENDED_PARAMETER *, ULONG);
static HANDLE tile;
static uint64_t empty_view;
static INIT_ONCE made = INIT_ONCE_STATIC_INIT;

// Shows `bytes` of a section in the reservation that reaches from `at` to `end`. What is behind them stays reserved.
static int show(uint64_t at, uint64_t end, HANDLE section, uint64_t offset, uint64_t bytes, DWORD protection) {
    void *place = (void *)(uintptr_t)at;
    if (bytes < end - at && !VirtualFree(place, bytes, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER)) return 0;
    return map(section, GetCurrentProcess(), place, offset, bytes, MEM_REPLACE_PLACEHOLDER, protection, NULL, 0) != NULL;
}

// Shows the pattern from `at` to `to`.
static int fill(uint64_t at, uint64_t to, uint64_t end) {
    while (at < to) {
        uint64_t bytes = to - at < TILE ? to - at : TILE;
        if (!show(at, end, tile, 0, bytes, PAGE_READONLY)) return 0;
        at += bytes;
    }
    return 1;
}

// Gives back every part of a view, whole or not.
static void give_back(uint64_t view) {
    for (uint64_t at = view; at < view + SPACE + TILE;) {
        MEMORY_BASIC_INFORMATION part;
        void *place = (void *)(uintptr_t)at;
        if (VirtualQuery(place, &part, sizeof part) == 0) return;
        at += part.RegionSize;
        if (part.Type == MEM_MAPPED) UnmapViewOfFile(place);
        else VirtualFree(place, 0, MEM_RELEASE);
    }
}

typedef struct {
    uint64_t at;
    const uint8_t *from;
    uint64_t bytes;
} Bank;

// The pattern everywhere but in the banks, which are in the order of their addresses.
static uint64_t build(const Bank *banks, int count) {
    void *start = reserve(NULL, NULL, SPACE + TILE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, NULL, 0);
    if (start == NULL) return 0;
    uint64_t view = (uint64_t)(uintptr_t)start, end = view + SPACE + TILE, done = view;
    for (int i = 0; i < count; i++) {
        if (banks[i].bytes == 0) continue;
        uint64_t at = view + banks[i].at;
        const Head *head = section_of(banks[i].from);
        if (head == NULL || !fill(done, at, end) ||
            !show(at, end, head->section, (uint64_t)(banks[i].from - (const uint8_t *)head), banks[i].bytes, PAGE_READWRITE)) {
            give_back(view);
            return 0;
        }
        done = at + banks[i].bytes;
    }
    if (fill(done, end, end)) return view;
    give_back(view);
    return 0;
}

static BOOL CALLBACK make(INIT_ONCE *once, void *argument, void **context) {
    (void)once;
    (void)argument;
    (void)context;
    HMODULE system = GetModuleHandleW(L"kernelbase.dll");
    if (system == NULL) return TRUE;
    reserve = (void *)GetProcAddress(system, "VirtualAlloc2");
    map = (void *)GetProcAddress(system, "MapViewOfFile3");
    if (reserve == NULL || map == NULL) return TRUE;
    tile = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, TILE, NULL);
    void *bytes = tile == NULL ? NULL : MapViewOfFile(tile, FILE_MAP_WRITE, 0, 0, 0);
    if (bytes == NULL) return TRUE;
    memset(bytes, PATTERN_BYTE, TILE);
    UnmapViewOfFile(bytes);
    empty_view = build(NULL, 0);
    return TRUE;
}

uint64_t rewiind_guest_view_page(void) { return GRAIN; }

uint64_t rewiind_guest_view_empty(void) {
    InitOnceExecuteOnce(&made, make, NULL, NULL);
    return empty_view;
}

uint64_t rewiind_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes) {
    const Bank banks[4] = {
        {0x80000000, mem1, mem1_bytes}, {0x90000000, mem2, mem2_bytes},
        {0xc0000000, mem1, mem1_bytes}, {0xd0000000, mem2, mem2_bytes},
    };
    for (int i = 0; i < 4; i++) {
        if (((uint64_t)(uintptr_t)banks[i].from | banks[i].bytes) & (GRAIN - 1)) return 0;
    }
    return rewiind_guest_view_empty() == 0 ? 0 : build(banks, 4);
}

void rewiind_guest_view_close(uint64_t view) { give_back(view); }

#else

uint64_t rewiind_guest_view_page(void) { return 1; }
uint64_t rewiind_guest_view_empty(void) { return 0; }
uint64_t rewiind_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes) {
    (void)mem1;
    (void)mem1_bytes;
    (void)mem2;
    (void)mem2_bytes;
    return 0;
}
void rewiind_guest_view_close(uint64_t view) { (void)view; }

#endif
