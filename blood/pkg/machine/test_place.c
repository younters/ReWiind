// Where a test's record is, as a test cannot reach the program's exports.
#include <stdint.h>

uint64_t alchemii_machine_test_place(const void *record) { return (uint64_t)record; }
