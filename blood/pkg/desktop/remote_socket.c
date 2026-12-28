// Optional Linux transport for a dedicated radio shared by library and game.
// One private SOCK_SEQPACKET connection per subscriber or search.
#include <stdint.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/socket.h>
#include <sys/un.h>

static int remote_socket(char kind) {
    const char *path = getenv("REWIIND_REMOTE_SOCKET");
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    if (!path || !*path || strlen(path) >= sizeof addr.sun_path) return -1;
    strcpy(addr.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) return -1;
    if (connect(fd, (struct sockaddr *)&addr, sizeof addr) ||
        send(fd, &kind, 1, MSG_NOSIGNAL) != 1) {
        close(fd);
        return -1;
    }
    return fd;
}

// The pairing UI is a separate Blood package. Keep the socket implementation here.
int rewiind_desktop_radio_search(void) {
    return remote_socket('S');
}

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
