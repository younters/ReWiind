// The view of guest memory (blood/pkg/machine/guest_ram.c), without the rest of the program, so that it can be tried
// on any system. From the repository root, on macOS or Linux, and then for Windows (on Windows itself `gcc` will do):
//
//   cc -std=c2x -o target/guest-view tests/guest-view.c blood/pkg/machine/guest_ram.c -lpthread && target/guest-view
//   x86_64-w64-mingw32-gcc -std=c2x -D_WIN32_WINNT=0x0A00 -o target/guest-view.exe tests/guest-view.c blood/pkg/machine/guest_ram.c

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#if defined(_WIN32)
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
// By the plain names, as the program calls them. The header's may go to the C library.
void *program_malloc(size_t bytes, size_t alignment) __asm__("_aligned_malloc");
void program_free(void *memory) __asm__("_aligned_free");
#endif

uint64_t rewiind_guest_view_open(uint8_t *mem1, size_t mem1_bytes, uint8_t *mem2, size_t mem2_bytes);
uint64_t rewiind_guest_view_page(void);
uint64_t rewiind_guest_view_empty(void);
void rewiind_guest_view_close(uint64_t view);

#define CHECK(what) ((what) ? (void)0 : (printf("line %d: %s\n", __LINE__, #what), exit(1)))

enum { MEM1 = 24 << 20, MEM2 = 64 << 20, SHOWN2 = 52 << 20, SPARE = 1 << 16 };

// RAM inside a block as the program's allocator gives it, moved to a page as `Ram.align` does.
typedef struct {
    uint8_t *block, *bytes;
} Ram;

static Ram ram(size_t bytes) {
    Ram made;
#if defined(_WIN32)
    made.block = program_malloc(bytes + SPARE, 16);
#else
    made.block = malloc(bytes + SPARE);
#endif
    CHECK(made.block != NULL);
    memset(made.block, 0, bytes + SPARE);
    uint64_t page = rewiind_guest_view_page();
    made.bytes = (uint8_t *)(((uintptr_t)made.block + page - 1) / page * page);
    return made;
}

static void release(Ram old) {
#if defined(_WIN32)
    program_free(old.block);
#else
    free(old.block);
#endif
}

static uint8_t at(uint64_t view, uint64_t address) { return *(volatile uint8_t *)(uintptr_t)(view + address); }
static void put(uint64_t view, uint64_t address, uint8_t byte) { *(volatile uint8_t *)(uintptr_t)(view + address) = byte; }

static void check_bank(uint64_t view, uint8_t *bytes, uint64_t shown, uint64_t first, uint64_t mirror) {
    const uint64_t offsets[] = {0, 1, 0xffff, 0x10000, 0xffffff, 0x1000000, shown - 1};
    for (size_t i = 0; i < sizeof offsets / sizeof *offsets; i++) {
        uint64_t offset = offsets[i];
        bytes[offset] = (uint8_t)(i + 1);
        CHECK(at(view, first + offset) == i + 1 && at(view, mirror + offset) == i + 1);
        put(view, first + offset, (uint8_t)(i + 11));
        CHECK(bytes[offset] == i + 11 && at(view, mirror + offset) == i + 11);
        put(view, mirror + offset, (uint8_t)(i + 21));
        CHECK(bytes[offset] == i + 21 && at(view, first + offset) == i + 21);
    }
}

static int in_ram(uint64_t address) {
    uint64_t folded = address & ~(uint64_t)0x40000000;
    return (folded >= 0x80000000 && folded < 0x80000000 + MEM1) || (folded >= 0x90000000 && folded < 0x90000000 + SHOWN2);
}

static void check_pattern(uint64_t view, int with_ram) {
    // One byte of every 64 KiB, and the last address with what a wide load there reads.
    for (uint64_t address = 0; address < (uint64_t)1 << 32; address += 0x10000) {
        if (!with_ram || !in_ram(address)) CHECK(at(view, address) == 0xe1 && at(view, address + 0xffff) == 0xe1);
    }
    for (uint64_t i = 0; i < 16; i++) CHECK(at(view, 0xffffffff + i) == 0xe1);
}

static void check_given_back(uint64_t view) {
#if defined(_WIN32)
    MEMORY_BASIC_INFORMATION part;
    CHECK(VirtualQuery((void *)(uintptr_t)view, &part, sizeof part) != 0);
    CHECK(part.State == MEM_FREE && (uintptr_t)part.BaseAddress + part.RegionSize >= view + ((uint64_t)1 << 32));
#else
    (void)view;
#endif
}

int main(void) {
    uint64_t empty = rewiind_guest_view_empty();
    if (empty == 0) {
        puts("The system refuses views.");
        return 2;
    }
    CHECK(rewiind_guest_view_empty() == empty);
    check_pattern(empty, 0);

    for (int round = 0; round < 8; round++) {
        Ram mem1 = ram(MEM1), mem2 = ram(MEM2);
        mem1.bytes[5] = 55;
        mem2.bytes[SHOWN2 - 2] = 66;
        uint64_t view = rewiind_guest_view_open(mem1.bytes, MEM1, mem2.bytes, SHOWN2);
        CHECK(view != 0 && view != empty);
        CHECK(mem1.bytes[5] == 55 && at(view, 0x80000005) == 55 && at(view, 0xc0000005) == 55);
        CHECK(at(view, 0x90000000 + SHOWN2 - 2) == 66 && at(view, 0xd0000000 + SHOWN2 - 2) == 66);
        check_bank(view, mem1.bytes, MEM1, 0x80000000, 0xc0000000);
        check_bank(view, mem2.bytes, SHOWN2, 0x90000000, 0xd0000000);
        check_pattern(view, 1);

        // Two titles at once see their own memory.
        Ram other1 = ram(MEM1), other2 = ram(MEM2);
        uint64_t second = rewiind_guest_view_open(other1.bytes, MEM1, other2.bytes, SHOWN2);
        CHECK(second != 0 && second != view);
        put(second, 0x80000100, 9);
        CHECK(other1.bytes[0x100] == 9 && at(view, 0x80000100) == 0);
        rewiind_guest_view_close(second);
        release(other1);
        release(other2);

        // The RAM outlives its view.
        put(view, 0x80000200, 7);
        rewiind_guest_view_close(view);
        check_given_back(view);
        CHECK(mem1.bytes[0x200] == 7);
        mem1.bytes[0x200] = 8;
        release(mem1);
        release(mem2);
    }
    check_pattern(empty, 0);

#if defined(_WIN32)
    // Blocks of every size and alignment, as the two functions serve the whole program.
    for (size_t alignment = 1; alignment <= 4096; alignment *= 2) {
        for (size_t bytes = 1; bytes <= 64 << 20; bytes *= 8) {
            uint8_t *block = program_malloc(bytes, alignment);
            CHECK(block != NULL && (uintptr_t)block % alignment == 0);
            block[0] = 1;
            block[bytes - 1] = 2;
            program_free(block);
        }
    }
    CHECK(program_malloc(SIZE_MAX - 8, 16) == NULL);
    program_free(NULL);
#endif

    Ram small = ram(MEM1);
    CHECK(rewiind_guest_view_open(small.bytes + 16, MEM1 - SPARE, small.bytes, SPARE) == 0);
    release(small);
    puts("ok");
    return 0;
}
