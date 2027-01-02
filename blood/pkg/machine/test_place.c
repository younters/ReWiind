// Where a test's record and its buffers are, as a test cannot reach the program's exports.
#include <stddef.h>
#include <stdint.h>

uint64_t rewiind_machine_test_place(const void *record) { return (uint64_t)record; }
uint64_t rewiind_machine_test_buffer(const void *items, size_t count) { (void)count; return (uint64_t)items; }
