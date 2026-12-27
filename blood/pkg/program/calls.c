// Made by scripts/blood-exports.py from pkg/machine/abi.blood. Change those, not this one.
//
// These functions first try the flat record alone, and only then take the machine out. A Blood function that can
// call C anywhere in it saves the arena in thread variables whenever it is called, and taking the machine out does.
// So both ways are functions of their own, and this file only chooses. It goes away once Blood can (README).
// The hash in a name is that of the signature on Blood's side, so
// files that do not belong together do not link.

#include <stddef.h>
#include <stdint.h>
#include <string.h>

// Where games see the registers of devices, but for the graphics port, whose blocks may wait in the record
// (specs/02a-registers.md). Only a guess at the way that will answer: both know all addresses.
static inline int is_device(uint32_t address) { return address >> 25 == 0xcc000000 >> 25 && address >> 5 != 0xcc008000 >> 5; }

struct answer_i32 { int32_t given, value; };
_Static_assert(offsetof(struct answer_i32, value) == 4, "Answer_i32 in exports.blood");
struct answer_u32 { uint32_t given, value; };
_Static_assert(offsetof(struct answer_u32, value) == 4, "Answer_u32 in exports.blood");
struct answer_u64 { uint64_t given, value; };
_Static_assert(offsetof(struct answer_u64, value) == 8, "Answer_u64 in exports.blood");

enum {
    DISPATCH_MSR = 664,
    DISPATCH_DIRTY = 5160,
    DISPATCH_CONTEXT = 5472,
    DISPATCH_TAG = 5488,
    DISPATCH_HITS = 5496,
    DISPATCH_ENTRIES = 20816,
    DISPATCH_ENTRY_SIZE = 16,
    DISPATCH_ENTRY_ID = 8,
    DISPATCH_MSR_MASK = 0x4020,
    DISPATCH_HASH = 0x9e3779b1,
    ENTRY_BITS = 11,
    BOUNDARY = 2,
};

struct answer_u32 alchemii_alchemii_quick_verify_region_entry_d03a4d58(void *record, uint32_t base, uint32_t end, uint32_t number, uint32_t entry);
uint32_t alchemii_alchemii_slow_verify_region_entry_d03a4d58(void *record, uint32_t base, uint32_t end, uint32_t number, uint32_t entry);
uint32_t alchemii_alchemii_pprt_verify_region_entry(void *record, uint32_t base, uint32_t end, uint32_t number, uint32_t entry) {
    struct answer_u32 quick = alchemii_alchemii_quick_verify_region_entry_d03a4d58(record, base, end, number, entry);
    return quick.given ? quick.value : alchemii_alchemii_slow_verify_region_entry_d03a4d58(record, base, end, number, entry);
}

struct answer_u32 alchemii_alchemii_quick_region_exit_branch_50d5b989(void *record, uint64_t deadline, uint32_t executed, uint32_t interval, uint32_t branch, uint32_t target, uint32_t link, uint64_t back_limit);
uint32_t alchemii_alchemii_slow_region_exit_branch_50d5b989(void *record, uint64_t deadline, uint32_t executed, uint32_t interval, uint32_t branch, uint32_t target, uint32_t link, uint64_t back_limit);
uint32_t alchemii_alchemii_pprt_region_exit_branch(void *record, uint64_t deadline, uint32_t executed, uint32_t interval, uint32_t branch, uint32_t target, uint32_t link, uint64_t back_limit) {
    struct answer_u32 quick = alchemii_alchemii_quick_region_exit_branch_50d5b989(record, deadline, executed, interval, branch, target, link, back_limit);
    return quick.given ? quick.value : alchemii_alchemii_slow_region_exit_branch_50d5b989(record, deadline, executed, interval, branch, target, link, back_limit);
}

struct answer_i32 alchemii_alchemii_quick_play_enter_slice_8ad0e91f(void *record, uint64_t deadline);
int32_t alchemii_alchemii_slow_play_enter_slice_8ad0e91f(void *record, uint64_t deadline);
int32_t alchemii_alchemii_pprt_play_enter_slice(void *record, uint64_t deadline) {
    struct answer_i32 quick = alchemii_alchemii_quick_play_enter_slice_8ad0e91f(record, deadline);
    return quick.given ? quick.value : alchemii_alchemii_slow_play_enter_slice_8ad0e91f(record, deadline);
}

struct answer_i32 alchemii_alchemii_quick_play_block_service_891c45bd(void *record, int32_t countdown, uint64_t deadline, uint32_t pc, uint32_t cycles, uint32_t flags);
int32_t alchemii_alchemii_slow_play_block_service_891c45bd(void *record, int32_t countdown, uint64_t deadline, uint32_t pc, uint32_t cycles, uint32_t flags);
int32_t alchemii_alchemii_pprt_play_block_service(void *record, int32_t countdown, uint64_t deadline, uint32_t pc, uint32_t cycles, uint32_t flags) {
    struct answer_i32 quick = alchemii_alchemii_quick_play_block_service_891c45bd(record, countdown, deadline, pc, cycles, flags);
    return quick.given ? quick.value : alchemii_alchemii_slow_play_block_service_891c45bd(record, countdown, deadline, pc, cycles, flags);
}

struct answer_u64 alchemii_alchemii_quick_play_return_c90137af(void *record, int32_t countdown, uint32_t pc, uint64_t deadline, uint32_t depth);
uint64_t alchemii_alchemii_slow_play_return_c90137af(void *record, int32_t countdown, uint32_t pc, uint64_t deadline, uint32_t depth);
uint64_t alchemii_alchemii_pprt_play_return(void *record, int32_t countdown, uint32_t pc, uint64_t deadline, uint32_t depth) {
    struct answer_u64 quick = alchemii_alchemii_quick_play_return_c90137af(record, countdown, pc, deadline, depth);
    return quick.given ? quick.value : alchemii_alchemii_slow_play_return_c90137af(record, countdown, pc, deadline, depth);
}

struct answer_u64 alchemii_alchemii_quick_play_redispatch_8cdeeb51(void *record, uint64_t deadline, uint32_t depth);
uint64_t alchemii_alchemii_slow_play_redispatch_8cdeeb51(void *record, uint64_t deadline, uint32_t depth);
uint64_t alchemii_alchemii_pprt_play_redispatch(void *record, uint64_t deadline, uint32_t depth) {
    struct answer_u64 quick = alchemii_alchemii_quick_play_redispatch_8cdeeb51(record, deadline, depth);
    return quick.given ? quick.value : alchemii_alchemii_slow_play_redispatch_8cdeeb51(record, deadline, depth);
}

struct answer_u32 alchemii_alchemii_quick_dispatch_next_id_ac535af9(void *record, uint32_t target);
uint32_t alchemii_alchemii_slow_dispatch_next_id_ac535af9(void *record, uint32_t target);
static __attribute__((noinline)) uint32_t dispatch_fallback(void *record, uint32_t target) {
    struct answer_u32 quick = alchemii_alchemii_quick_dispatch_next_id_ac535af9(record, target);
    return quick.given ? quick.value : alchemii_alchemii_slow_dispatch_next_id_ac535af9(record, target);
}
uint32_t alchemii_alchemii_pprt_dispatch_next_id(void *record, uint32_t target) {
#if UINTPTR_MAX == UINT64_MAX && (defined(__aarch64__) || defined(__x86_64__))
    unsigned char *bytes = record;
    uint32_t msr, dirty, tag, id;
    uint64_t context, key, hits;
    memcpy(&msr, bytes + DISPATCH_MSR, sizeof msr);
    memcpy(&dirty, bytes + DISPATCH_DIRTY, sizeof dirty);
    memcpy(&context, bytes + DISPATCH_CONTEXT, sizeof context);
    if (context == ((uint64_t)dirty << 32 | (msr & DISPATCH_MSR_MASK))) {
        memcpy(&tag, bytes + DISPATCH_TAG, sizeof tag);
        uint32_t slot = (target * (uint32_t)DISPATCH_HASH) >> (32 - ENTRY_BITS);
        const unsigned char *entry = bytes + DISPATCH_ENTRIES + slot * DISPATCH_ENTRY_SIZE;
        memcpy(&key, entry, sizeof key);
        if (key == ((uint64_t)tag << 32 | target)) {
            memcpy(&id, entry + DISPATCH_ENTRY_ID, sizeof id);
            memcpy(&hits, bytes + DISPATCH_HITS, sizeof hits);
            hits++;
            memcpy(bytes + DISPATCH_HITS, &hits, sizeof hits);
            return id > BOUNDARY ? id : 0;
        }
    }
#endif
    return dispatch_fallback(record, target);
}

struct answer_u32 alchemii_alchemii_quick_load_slow_9cb068ca(void *record, uint32_t address, uint32_t width, uint64_t time, uint64_t *out);
uint32_t alchemii_alchemii_slow_load_slow_9cb068ca(void *record, uint32_t address, uint32_t width, uint64_t time, uint64_t *out);
uint32_t alchemii_alchemii_pprt_load_slow(void *record, uint32_t address, uint32_t width, uint64_t time, uint64_t *out) {
    struct answer_u32 quick = alchemii_alchemii_quick_load_slow_9cb068ca(record, address, width, time, out);
    return quick.given ? quick.value : alchemii_alchemii_slow_load_slow_9cb068ca(record, address, width, time, out);
}

struct answer_u32 alchemii_alchemii_quick_store_slow_feb7487e(void *record, uint32_t address, uint64_t value, uint64_t time, uint32_t width, uint32_t pc);
uint32_t alchemii_alchemii_slow_store_slow_feb7487e(void *record, uint32_t address, uint64_t value, uint64_t time, uint32_t width, uint32_t pc);
uint32_t alchemii_alchemii_pprt_store_slow(void *record, uint32_t address, uint64_t value, uint64_t time, uint32_t width, uint32_t pc) {
    if (is_device(address)) return alchemii_alchemii_slow_store_slow_feb7487e(record, address, value, time, width, pc);
    struct answer_u32 quick = alchemii_alchemii_quick_store_slow_feb7487e(record, address, value, time, width, pc);
    return quick.given ? quick.value : alchemii_alchemii_slow_store_slow_feb7487e(record, address, value, time, width, pc);
}

struct answer_u32 alchemii_alchemii_quick_load_multiple_afeb81e5(void *record, uint32_t address, uint32_t first);
uint32_t alchemii_alchemii_slow_load_multiple_afeb81e5(void *record, uint32_t address, uint32_t first);
uint32_t alchemii_alchemii_pprt_load_multiple(void *record, uint32_t address, uint32_t first) {
    struct answer_u32 quick = alchemii_alchemii_quick_load_multiple_afeb81e5(record, address, first);
    return quick.given ? quick.value : alchemii_alchemii_slow_load_multiple_afeb81e5(record, address, first);
}

struct answer_u32 alchemii_alchemii_quick_store_multiple_afeb81e5(void *record, uint32_t address, uint32_t first);
uint32_t alchemii_alchemii_slow_store_multiple_afeb81e5(void *record, uint32_t address, uint32_t first);
uint32_t alchemii_alchemii_pprt_store_multiple(void *record, uint32_t address, uint32_t first) {
    struct answer_u32 quick = alchemii_alchemii_quick_store_multiple_afeb81e5(record, address, first);
    return quick.given ? quick.value : alchemii_alchemii_slow_store_multiple_afeb81e5(record, address, first);
}

struct answer_u32 alchemii_alchemii_quick_psq_load_a74abd65(void *record, uint32_t address, uint32_t reg, uint32_t quantizer, uint32_t single);
uint32_t alchemii_alchemii_slow_psq_load_a74abd65(void *record, uint32_t address, uint32_t reg, uint32_t quantizer, uint32_t single);
uint32_t alchemii_alchemii_pprt_psq_load(void *record, uint32_t address, uint32_t reg, uint32_t quantizer, uint32_t single) {
    struct answer_u32 quick = alchemii_alchemii_quick_psq_load_a74abd65(record, address, reg, quantizer, single);
    return quick.given ? quick.value : alchemii_alchemii_slow_psq_load_a74abd65(record, address, reg, quantizer, single);
}

struct answer_u32 alchemii_alchemii_quick_psq_store_82bd2c7d(void *record, uint32_t address, uint32_t reg, uint32_t quantizer, uint32_t single, uint64_t time, uint32_t pc);
uint32_t alchemii_alchemii_slow_psq_store_82bd2c7d(void *record, uint32_t address, uint32_t reg, uint32_t quantizer, uint32_t single, uint64_t time, uint32_t pc);
uint32_t alchemii_alchemii_pprt_psq_store(void *record, uint32_t address, uint32_t reg, uint32_t quantizer, uint32_t single, uint64_t time, uint32_t pc) {
    if (is_device(address)) return alchemii_alchemii_slow_psq_store_82bd2c7d(record, address, reg, quantizer, single, time, pc);
    struct answer_u32 quick = alchemii_alchemii_quick_psq_store_82bd2c7d(record, address, reg, quantizer, single, time, pc);
    return quick.given ? quick.value : alchemii_alchemii_slow_psq_store_82bd2c7d(record, address, reg, quantizer, single, time, pc);
}

struct answer_u64 alchemii_alchemii_quick_jit_load_bd77e037(void *record, uint32_t address, uint32_t bytes);
uint64_t alchemii_alchemii_slow_jit_load_bd77e037(void *record, uint32_t address, uint32_t bytes);
uint64_t alchemii_alchemii_jit_load(void *record, uint32_t address, uint32_t bytes) {
    struct answer_u64 quick = alchemii_alchemii_quick_jit_load_bd77e037(record, address, bytes);
    return quick.given ? quick.value : alchemii_alchemii_slow_jit_load_bd77e037(record, address, bytes);
}

struct answer_u32 alchemii_alchemii_quick_jit_store_4031abc5(void *record, uint32_t address, uint32_t value, uint32_t how, uint64_t before);
uint32_t alchemii_alchemii_slow_jit_store_4031abc5(void *record, uint32_t address, uint32_t value, uint32_t how, uint64_t before);
uint32_t alchemii_alchemii_jit_store(void *record, uint32_t address, uint32_t value, uint32_t how, uint64_t before) {
    struct answer_u32 quick = alchemii_alchemii_quick_jit_store_4031abc5(record, address, value, how, before);
    return quick.given ? quick.value : alchemii_alchemii_slow_jit_store_4031abc5(record, address, value, how, before);
}

struct answer_u32 alchemii_alchemii_quick_jit_multiple_e916596e(void *record, uint32_t address, uint32_t first, uint32_t write);
uint32_t alchemii_alchemii_slow_jit_multiple_e916596e(void *record, uint32_t address, uint32_t first, uint32_t write);
uint32_t alchemii_alchemii_jit_multiple(void *record, uint32_t address, uint32_t first, uint32_t write) {
    struct answer_u32 quick = alchemii_alchemii_quick_jit_multiple_e916596e(record, address, first, write);
    return quick.given ? quick.value : alchemii_alchemii_slow_jit_multiple_e916596e(record, address, first, write);
}

struct answer_u32 alchemii_alchemii_quick_jit_float_transfer_f910fcd7(void *record, uint32_t address, uint32_t reg, uint32_t how, uint64_t before);
uint32_t alchemii_alchemii_slow_jit_float_transfer_f910fcd7(void *record, uint32_t address, uint32_t reg, uint32_t how, uint64_t before);
uint32_t alchemii_alchemii_jit_float_transfer(void *record, uint32_t address, uint32_t reg, uint32_t how, uint64_t before) {
    struct answer_u32 quick = alchemii_alchemii_quick_jit_float_transfer_f910fcd7(record, address, reg, how, before);
    return quick.given ? quick.value : alchemii_alchemii_slow_jit_float_transfer_f910fcd7(record, address, reg, how, before);
}

struct answer_u32 alchemii_alchemii_quick_jit_paired_transfer_f910fcd7(void *record, uint32_t address, uint32_t reg, uint32_t how, uint64_t before);
uint32_t alchemii_alchemii_slow_jit_paired_transfer_f910fcd7(void *record, uint32_t address, uint32_t reg, uint32_t how, uint64_t before);
uint32_t alchemii_alchemii_jit_paired_transfer(void *record, uint32_t address, uint32_t reg, uint32_t how, uint64_t before) {
    struct answer_u32 quick = alchemii_alchemii_quick_jit_paired_transfer_f910fcd7(record, address, reg, how, before);
    return quick.given ? quick.value : alchemii_alchemii_slow_jit_paired_transfer_f910fcd7(record, address, reg, how, before);
}

struct answer_u64 alchemii_alchemii_quick_jit_write_msr_11a75ea0(void *record, uint64_t executed, uint32_t value);
uint64_t alchemii_alchemii_slow_jit_write_msr_11a75ea0(void *record, uint64_t executed, uint32_t value);
uint64_t alchemii_alchemii_jit_write_msr(void *record, uint64_t executed, uint32_t value) {
    struct answer_u64 quick = alchemii_alchemii_quick_jit_write_msr_11a75ea0(record, executed, value);
    return quick.given ? quick.value : alchemii_alchemii_slow_jit_write_msr_11a75ea0(record, executed, value);
}
