#include "remote_socket.h"

// The normal Linux HID backend uses handle 1. Zero means unavailable.
uint64_t rewiind_desktop_radio_start(void) {
    if (!getenv("REWIIND_REMOTE_SOCKET")) return 1;
    int fd = remote_socket('R');
    return fd < 0 ? 0 : (uint64_t)fd + 2;
}

void rewiind_desktop_radio_stop(uint64_t handle) {
    if (handle >= 2) close((int)(handle - 2));
}

bool rewiind_desktop_radio_send(uint64_t handle, uint32_t line, const uint8_t *bytes, uint64_t count) {
    return handle >= 2 && line == 1 && count && count <= 64 &&
        send((int)(handle - 2), bytes, count, MSG_NOSIGNAL) == (ssize_t)count;
}

int32_t rewiind_desktop_radio_poll(uint64_t handle, uint32_t *line, uint8_t *data,
                                   uint64_t capacity, uint64_t *length) {
    if (handle < 2) return 0;
    uint8_t frame[65];
    ssize_t n = recv((int)(handle - 2), frame, sizeof frame, MSG_TRUNC);
    if (n < 1 || n > (ssize_t)sizeof frame || (uint64_t)(n - 1) > capacity ||
        frame[0] < 1 || frame[0] > 3) return 0;
    *line = 1;
    *length = n - 1;
    memcpy(data, frame + 1, *length);
    return frame[0];
}
