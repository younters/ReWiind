#include <stdint.h>

// The exports, each passed on to `webgpu_worker.abi.call` with its place in that file's `Call`.

enum call {
    SETTLED, CREATE, INPUT, MESSAGE, MESSAGE_LENGTH, MAX_TEXTURE_SIZE, PREPARE_START, PREPARE_DISPLAY,
    APPLY_DISPLAY, WINDOW_FIELD, COMMANDS, CONFIGURE, CHECK_FIELD, TAKE_PIPELINE_DESCRIPTION,
    DESCRIPTION_WORDS, WARM_PIPELINE, SERVICE_PIPELINES, GENERAL_DRAWS, TAKE_DISPLAY, FIELD_CYCLE, FIELD_WIDE,
    FIELD_NATIVE_SIZE, FREE_FIELD, SHOWN_SIZE, SHOW, FIELDS_SETTLED, SET_OBSERVATION, TAKE_OBSERVATION,
    OBSERVATION_LENGTH, CAPTURE, PEEK, COPY, DRAWS, BOX, PIXELS,
};

double rewiind_webgpu_call(uint32_t kind, uint32_t a, uint32_t b, uint32_t c, uint32_t d, uint32_t e, uint32_t f);

#define EXPORT(name) __attribute__((export_name(#name))) name
#define CALL(kind, a, b, c, d, e, f) rewiind_webgpu_call(kind, a, b, c, d, e, f)

static uint32_t bits(float value) {
    union { float number; uint32_t bits; } both = { value };
    return both.bits;
}

void EXPORT(rewiind_webgpu_settled)(uint32_t token, int32_t status, uint32_t value) {
    CALL(SETTLED, token, (uint32_t)status, value, 0, 0, 0);
}
void EXPORT(rewiind_gpu_create)(uint32_t job, uint32_t width, uint32_t height) {
    CALL(CREATE, job, width, height, 0, 0, 0);
}
uint32_t EXPORT(rewiind_gpu_input)(uint32_t length) { return (uint32_t)CALL(INPUT, length, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_message)(void) { return (uint32_t)CALL(MESSAGE, 0, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_message_length)(void) { return (uint32_t)CALL(MESSAGE_LENGTH, 0, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_max_texture_size)(void) { return (uint32_t)CALL(MAX_TEXTURE_SIZE, 0, 0, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_prepare_start)(uint32_t job, uint32_t scale, uint32_t anisotropy, uint32_t msaa, uint32_t hud, uint32_t mode) {
    CALL(PREPARE_START, job, scale, anisotropy, msaa, hud, mode);
}
void EXPORT(rewiind_gpu_prepare_display)(uint32_t job, uint32_t scale, uint32_t anisotropy, uint32_t msaa, uint32_t hud) {
    CALL(PREPARE_DISPLAY, job, scale, anisotropy, msaa, hud, 0);
}
void EXPORT(rewiind_gpu_apply_display)(void) { CALL(APPLY_DISPLAY, 0, 0, 0, 0, 0, 0); }
int32_t EXPORT(rewiind_gpu_window_field)(uint32_t length) {
    return (int32_t)CALL(WINDOW_FIELD, length, 0, 0, 0, 0, 0);
}
int32_t EXPORT(rewiind_gpu_commands)(uint32_t length) { return (int32_t)CALL(COMMANDS, length, 0, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_configure)(uint32_t depth, uint32_t transform) {
    CALL(CONFIGURE, depth, transform, 0, 0, 0, 0);
}
uint32_t EXPORT(rewiind_gpu_check_field)(uint32_t reply, uint32_t job) {
    return (uint32_t)CALL(CHECK_FIELD, reply, job, 0, 0, 0, 0);
}
uint32_t EXPORT(rewiind_gpu_take_pipeline_description)(void) {
    return (uint32_t)CALL(TAKE_PIPELINE_DESCRIPTION, 0, 0, 0, 0, 0, 0);
}
uint32_t EXPORT(rewiind_gpu_description_words)(void) { return (uint32_t)CALL(DESCRIPTION_WORDS, 0, 0, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_warm_pipeline)(uint32_t words) { CALL(WARM_PIPELINE, words, 0, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_service_pipelines)(void) { CALL(SERVICE_PIPELINES, 0, 0, 0, 0, 0, 0); }
double EXPORT(rewiind_gpu_general_draws)(void) { return CALL(GENERAL_DRAWS, 0, 0, 0, 0, 0, 0); }
double EXPORT(rewiind_gpu_draws)(void) { return CALL(DRAWS, 0, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_take_display)(void) { return (uint32_t)CALL(TAKE_DISPLAY, 0, 0, 0, 0, 0, 0); }
double EXPORT(rewiind_gpu_field_cycle)(uint32_t id) { return CALL(FIELD_CYCLE, id, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_field_wide)(uint32_t id) { return (uint32_t)CALL(FIELD_WIDE, id, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_field_native_size)(uint32_t id) {
    return (uint32_t)CALL(FIELD_NATIVE_SIZE, id, 0, 0, 0, 0, 0);
}
void EXPORT(rewiind_gpu_free_field)(uint32_t id) { CALL(FREE_FIELD, id, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_shown_size)(uint32_t place) { return (uint32_t)CALL(SHOWN_SIZE, place, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_show)(uint32_t id, uint32_t width, uint32_t height, uint32_t filter, float sharpness, uint32_t flags) {
    return (uint32_t)CALL(SHOW, id, width, height, filter, bits(sharpness), flags);
}
uint32_t EXPORT(rewiind_gpu_settled)(uint32_t in_flight, uint32_t job) {
    return (uint32_t)CALL(FIELDS_SETTLED, in_flight, job, 0, 0, 0, 0);
}
void EXPORT(rewiind_gpu_set_observation)(uint32_t interval) { CALL(SET_OBSERVATION, interval, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_take_observation)(void) { return (uint32_t)CALL(TAKE_OBSERVATION, 0, 0, 0, 0, 0, 0); }
uint32_t EXPORT(rewiind_gpu_observation_length)(void) { return (uint32_t)CALL(OBSERVATION_LENGTH, 0, 0, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_capture)(uint32_t job) { CALL(CAPTURE, job, 0, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_peek)(uint32_t job, uint32_t length) { CALL(PEEK, job, length, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_copy)(uint32_t job, uint32_t length) { CALL(COPY, job, length, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_box)(uint32_t job) { CALL(BOX, job, 0, 0, 0, 0, 0); }
void EXPORT(rewiind_gpu_pixels)(uint32_t job) { CALL(PIXELS, job, 0, 0, 0, 0, 0); }
