// Runs every Play function of two libraries on the same random machine states and compares
// what each leaves in the state, in guest memory and in its calls to the outside.
// Built by diff.py, which writes the stubs for the outside.
#include <dlfcn.h>
#include <math.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define M1 (24u << 20)
#define M2 (64u << 20)
#define STATE 0x10000
#define LOG 4096
#define WINDOW 0x10000

static uint8_t *mem1, *mem2, *keep1, *keep2;
static uint8_t state[STATE] __attribute__((aligned(64))), before[STATE], after[STATE];
static uint64_t seed;
static uint64_t next(void) {
    seed ^= seed << 13;
    seed ^= seed >> 7;
    seed ^= seed << 17;
    return seed;
}
typedef struct {
    int id;
    uint64_t args[6];
} Call;
static Call logs[2][LOG];
static int counts[2], side, budget;
static sigjmp_buf out;
static uint64_t outside;
static uint64_t onext(void) {
    outside ^= outside << 13;
    outside ^= outside >> 7;
    outside ^= outside << 17;
    return outside;
}
#define WINDOWS 3
static uint32_t window[WINDOWS];

const char *stub_name(int id);
int stub_ints(int id);
// A stand-in for everything outside: notes the call, changes some state, returns something.
uint64_t stub(int id, uint64_t *args) {
    int n = counts[side];
    if (n < LOG) {
        logs[side][n].id = id;
        for (int i = 0; i < 6; i++) {
            uint64_t v = i < stub_ints(id) ? args[i] : 0;
            // Addresses of locals differ.
            if (v - (uint64_t)&n + 0x100000 < 0x200000) v = 1;
            logs[side][n].args[i] = v;
        }
        counts[side]++;
    }
    if (--budget < 0) siglongjmp(out, 2);
    uint64_t r = onext();
    if ((r & 3) == 0) ((uint32_t *)state)[r >> 8 & 31] = onext();
    const char *name = stub_name(id);
    if (strstr(name, "alchemii_play_f") || strstr(name, "service")) {
        if (r >> 16 & 1) return 0x80000000u;
        return r >> 32 & 0xffff;
    }
    if (strstr(name, "read") || strstr(name, "load")) return r >> 8;
    return (r >> 16 & 3) == 0 ? 0x80000000u : (r >> 16 & 3) == 1 ? 1 : 0;
}
static void crash(int s, siginfo_t *i, void *c) {
    (void)i, (void)c;
    siglongjmp(out, s == SIGALRM ? 3 : 1);
}

static uint32_t reg_value(void) {
    uint64_t r = next();
    switch (r % 8) {
    case 0:
        return r >> 8;
    case 1:
        return r >> 8 & 0xff;
    case 2:
        return -(r >> 8 & 0xff);
    default: {
        uint32_t w = window[(r >> 8) % WINDOWS];
        return w + ((r >> 16 & (WINDOW - 1)) & ~((r >> 40 & 7) ? 3 : 0));
    }
    }
}
static double float_value(void) {
    uint64_t r = next();
    union {
        uint64_t u;
        double d;
        float f;
    } x;
    switch (r % 16) {
    case 0:
        return 0;
    case 1:
        return -0.0;
    case 2:
        x.u = next();
        return x.d;
    case 3:
        return INFINITY;
    case 4:
        return NAN;
    case 5:
        return (int)(r >> 8 & 0xffff) - 0x8000;
    default:
        return (float)((double)(int32_t)(r >> 32) / 65536.0);
    }
}

typedef int32_t (*Play)(void *, int32_t, int32_t, int32_t, int32_t, int32_t);

int main(int argc, char **argv) {
    void *lib[2] = {dlopen(argv[1], RTLD_NOW), dlopen(argv[2], RTLD_NOW)};
    if (!lib[0] || !lib[1]) return puts(dlerror()), 1;
    FILE *list = fopen(argv[3], "r");
    int runs = argc > 4 ? atoi(argv[4]) : 10;
    const char *only = argc > 5 ? argv[5] : 0;
    int flags = MAP_ANON | MAP_PRIVATE | MAP_NORESERVE;
    mem1 = mmap(0, 1ull << 33, PROT_NONE, flags, -1, 0);
    mem2 = mem1 + (1ull << 32);
    mprotect(mem1, M1, 3);
    mprotect(mem2, M2, 3);
    keep1 = malloc(3 * WINDOW * 2);
    static uint64_t pages[1 << 16];
    static uint64_t lines[1 << 20];
    static uint8_t zeros[1 << 22];
    static char altstack[1 << 16];
    stack_t ss = {.ss_sp = altstack, .ss_size = sizeof altstack};
    sigaltstack(&ss, 0);
    struct sigaction sa = {.sa_sigaction = crash, .sa_flags = SA_SIGINFO | SA_ONSTACK | SA_NODEFER};
    sigaction(SIGSEGV, &sa, 0);
    sigaction(SIGBUS, &sa, 0);
    sigaction(SIGTRAP, &sa, 0);
    sigaction(SIGILL, &sa, 0);
    sigaction(SIGALRM, &sa, 0);
    char name[256];
    int bad = 0, ran = 0, crashed = 0, functions = 0, returned = 0, shown = 0;
    static uint8_t *win[WINDOWS], save[WINDOWS][WINDOW + 256], result[WINDOWS][WINDOW + 256];
    while (fscanf(list, "%255s", name) == 1) {
        if (only && strcmp(only, name)) continue;
        Play f[2] = {(Play)dlsym(lib[0], name), (Play)dlsym(lib[1], name)};
        if (!f[0] || !f[1]) continue;
        functions++;
        int wrong = 0;
        for (int run = 0; run < runs && !wrong; run++) {
            seed = 0x9e3779b97f4a7c15ull * (run + 1);
            for (char *c = name; *c; c++) seed = seed * 31 + *c;
            next();
            for (int i = 0; i < WINDOWS; i++) {
                uint32_t off = (next() % (M1 - 2 * WINDOW)) & ~0xffffu;
                window[i] = 0x80000000u + off;
                win[i] = mem1 + 0;
                win[i] = mem1 + (off ^ 0);
                for (int k = 0; k < WINDOW + 256; k += 4) {
                    uint32_t v = next() & 1 ? __builtin_bswap32(reg_value()) : 0;
                    if (next() % 4 == 0) {
                        union { float f; uint32_t u; } x = {.f = float_value()};
                        v = __builtin_bswap32(x.u);
                    }
                    memcpy(save[i] + k, &v, 4);
                }
            }
            for (int i = 0; i < STATE; i++) state[i] = 0;
            uint32_t *w = (uint32_t *)state;
            for (int i = 0; i < 32; i++) w[i] = reg_value();
            for (int i = 0x80; i < 0x280; i += 8) {
                double d = float_value();
                memcpy(state + i, &d, 8);
            }
            for (int i = 0x280; i < 0x300; i += 4) w[i / 4] = next();
            uint64_t p = (uint64_t)mem1;
            memcpy(state + 0x1320, &p, 8);
            p = (uint64_t)mem2;
            memcpy(state + 0x1328, &p, 8);
            p = (uint64_t)pages;
            memcpy(state + 0x1338, &p, 8);
            p = (uint64_t)lines;
            memcpy(state + 0x1348, &p, 8);
            p = (uint64_t)zeros;
            memcpy(state + 0x13b0, &p, 8);
            state[0x135b] = next();
            state[0x135a] = next() % 8 == 0;
            int32_t entry = next() % 4 ? 0 : next() % 6;
            int32_t cd = next() % 1000, base = 0x80003000 + (next() & 0xfffc);
            int32_t lr = next() & 1 ? *(int32_t *)(state + 0x288) & ~3 : (int32_t)next();
            int32_t depth = next() % 4 == 0 ? 0 : 60;
            memcpy(before, state, STATE);
            uint64_t start = next();
            int how[2];
            int32_t ret[2] = {0, 0};
            for (side = 0; side < 2; side++) {
                counts[side] = 0;
                budget = 60;
                outside = start;
                memcpy(state, before, STATE);
                // Strays outside the windows: give back every page.
                mmap(mem1, M1, 3, flags | MAP_FIXED, -1, 0);
                mmap(mem2, M2, 3, flags | MAP_FIXED, -1, 0);
                memset(pages, 0, sizeof pages);
                memset(zeros, 0, 1 << 16);
                memset(lines, 0, 1 << 16);
                for (int i = 0; i < WINDOWS; i++) memcpy(win[i], save[i], WINDOW + 256);
                how[side] = sigsetjmp(out, 1);
                if (!how[side]) {
                    alarm(2);
                    ret[side] = f[side](state, entry, cd, base, lr, depth);
                }
                alarm(0);
                if (side == 0) {
                    memcpy(after, state, STATE);
                    for (int i = 0; i < WINDOWS; i++) memcpy(result[i], win[i], WINDOW + 256);
                }
            }
            ran++;
            if (how[0] || how[1]) crashed++;
            else returned++;
            // A crash stops each at its own point in reordered stores.
            char why[200] = "";
            if (how[0] != how[1]) sprintf(why, "ends %d %d", how[0], how[1]);
            else if (counts[0] != counts[1] && !how[0]) sprintf(why, "calls %d %d", counts[0], counts[1]);
            else if (ret[0] != ret[1]) sprintf(why, "returns %x %x", ret[0], ret[1]);
            int least = counts[0] < counts[1] ? counts[0] : counts[1];
            for (int i = 0; i < least && !*why; i++)
                if (memcmp(&logs[0][i], &logs[1][i], sizeof(Call))) {
                    Call *a = &logs[0][i], *b = &logs[1][i];
                    int k = 0;
                    while (k < 5 && a->args[k] == b->args[k]) k++;
                    sprintf(why, "call %d %.60s %.60s arg %d %llx %llx", i, stub_name(a->id),
                            stub_name(b->id), k, a->args[k], b->args[k]);
                }
            if (!*why && !how[0]) {
                for (int i = 0; i < STATE && !*why; i += 4)
                    if (*(uint32_t *)(state + i) != *(uint32_t *)(after + i))
                        sprintf(why, "state %x: %x %x (was %x)", i, *(uint32_t *)(after + i),
                                *(uint32_t *)(state + i), *(uint32_t *)(before + i));
                for (int i = 0; i < WINDOWS && !*why; i++)
                    for (int k = 0; k < WINDOW + 256 && !*why; k += 4)
                        if (*(uint32_t *)(win[i] + k) != *(uint32_t *)(result[i] + k))
                            sprintf(why, "memory %x: %x %x", window[i] + k,
                                    *(uint32_t *)(result[i] + k), *(uint32_t *)(win[i] + k));
            }
            if (*why) {
                wrong = 1;
                bad++;
                if (shown++ < 40) printf("%s run %d entry %d cd %d depth %d: %s\n", name, run, entry, cd, depth, why);
            }
        }
    }
    printf("%d functions, %d runs (%d returned, %d stopped early), %d functions differ\n", functions,
           ran, returned, crashed, bad);
    return bad != 0;
}
