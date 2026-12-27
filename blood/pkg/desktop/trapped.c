// A trap of Blood ends the process with `_exit(101)`: nothing unwinds, and no other thread finishes what it had to
// write. This `_exit` takes the place of the system's in a program that links it. After a trap it waits until the
// tasks that write files are through with everything handed to them, as Rust's saves outlive a panic.
// Only a call of `_exit` by name comes here, from the program or a library. The C library's own ways out do not:
// `exit`, a return from `main`, `quick_exit`, `_Exit`, `abort`, and a signal that ends the program.
#if !defined(__wasm__)
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <time.h>

#if defined(_WIN32)
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

static volatile LONG requested;
static BOOL WINAPI handle_interrupt(DWORD event) {
    if (event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT) return FALSE;
    InterlockedExchange(&requested, 1);
    return TRUE;
}

void rewiind_desktop_interrupts(bool enable) {
    if (enable) InterlockedExchange(&requested, 0);
    SetConsoleCtrlHandler(handle_interrupt, enable);
}

bool rewiind_desktop_end_asked(void) { return InterlockedCompareExchange(&requested, 0, 0) != 0; }
#endif

static _Atomic int32_t handed_over, trapped;
static _Thread_local int writes;

/// Files handed over (positive) or done with (negative).
void rewiind_desktop_count_files(int32_t change) { atomic_fetch_add(&handed_over, change); }
int32_t rewiind_desktop_is_trapped(void) { return atomic_load(&trapped); }
/// Nobody could finish the files if the calling thread trapped.
void rewiind_desktop_writes_files(void) { writes = 1; }

/// Before an end that unwinds nothing.
void rewiind_desktop_finish_files(void) {
    atomic_store(&trapped, 1);
    // Ten seconds: a disk that hangs must not keep a dead program.
    // By the clock, as each sleep takes longer than asked for.
    const struct timespec moment = {0, 1000000};
    struct timespec start, now;
    clock_gettime(CLOCK_MONOTONIC, &start);
    do {
        if (writes || atomic_load(&handed_over) <= 0) break;
        nanosleep(&moment, 0);
        clock_gettime(CLOCK_MONOTONIC, &now);
    } while (now.tv_sec - start.tv_sec < 10 || (now.tv_sec - start.tv_sec == 10 && now.tv_nsec < start.tv_nsec));
}

_Noreturn void _exit(int status) {
    if (status == 101) rewiind_desktop_finish_files();
    _Exit(status);
}
#endif
