// The page's functions, under the module names web/webgpu-imports.mjs and
// graphics-bindings.mjs give them, which Blood has no way to write. Also the one word that lives
// between exported calls, since Blood has no statics.

#include <stddef.h>
#include <stdint.h>

#ifndef __wasm__
#error "the webgpu package is for WebAssembly"
#endif

#define IMPORT(module, name) __attribute__((import_module(module), import_name(name)))

IMPORT("webgpu", "run") int32_t webgpu_run(const uint32_t *words, uint32_t count);
IMPORT("webgpu", "failureText") uint32_t webgpu_failure_text(uint8_t *text, uint32_t capacity);
IMPORT("webgpu", "limit") uint32_t webgpu_limit(uint32_t id);
IMPORT("webgpu", "canvasFormat") int32_t webgpu_canvas_format(void);
IMPORT("webgpu", "lastFailure") int32_t webgpu_last_failure(void);
IMPORT("webgpu", "onSubmittedWorkDone") int32_t webgpu_on_submitted_work_done(uint32_t token);

IMPORT("gpu", "warn") void gpu_warn(const uint8_t *text, uint32_t length);
IMPORT("gpu", "fail") void gpu_fail(const uint8_t *text, uint32_t length);
IMPORT("gpu", "complete") void gpu_complete(uint32_t job, int32_t status, const uint8_t *bytes, uint32_t length);

int32_t alchemii_page_run(const uint32_t *words, size_t count) { return webgpu_run(words, count); }
uint32_t alchemii_page_failure_text(uint8_t *text, size_t capacity) { return webgpu_failure_text(text, capacity); }
uint32_t alchemii_page_limit(uint32_t id) { return webgpu_limit(id); }
int32_t alchemii_page_canvas_format(void) { return webgpu_canvas_format(); }
int32_t alchemii_page_last_failure(void) { return webgpu_last_failure(); }
int32_t alchemii_page_watch_queue(uint32_t token) { return webgpu_on_submitted_work_done(token); }

void alchemii_page_warn(const uint8_t *text, size_t length) { gpu_warn(text, length); }
void alchemii_page_fail(const uint8_t *text, size_t length) { gpu_fail(text, length); }
void alchemii_page_complete(uint32_t job, int32_t status, const uint8_t *bytes, size_t length) {
    gpu_complete(job, status, bytes, length);
}

uint32_t alchemii_page_address(const uint8_t *bytes, size_t length) {
    (void)length;
    return (uint32_t)(uintptr_t)bytes;
}
uint32_t alchemii_page_words_address(const uint32_t *words, size_t length) {
    (void)length;
    return (uint32_t)(uintptr_t)words;
}

static uint64_t worker;
uint64_t alchemii_page_worker(void) { return worker; }
void alchemii_page_keep_worker(uint64_t handle) { worker = handle; }
