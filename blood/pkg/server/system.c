/* What the server asks of the system that Blood's library has no words for. Paths come as bytes with their
 * length; a failure is a negative number.
 * In the browser there is no server: its pages only take the pictures of links from this package. */
#ifndef __wasm__
#include <errno.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <unistd.h>
#include <arpa/inet.h>
#ifdef __APPLE__
#include <sys/acl.h>
#endif

/* The most that receiving (`way` 0) or sending (`way` 1) may wait. */
int rewiind_server_timeout(int socket, int way, unsigned milliseconds)
{
    struct timeval time = { milliseconds / 1000, (int) (milliseconds % 1000) * 1000 };
    return setsockopt(socket, SOL_SOCKET, way ? SO_SNDTIMEO : SO_RCVTIMEO, &time, sizeof(time));
}

/* Whether the connection failed. A peer that only ended its own side can still read the answer. */
int rewiind_server_gone(int socket)
{
    char byte;
    return recv(socket, &byte, 1, MSG_PEEK | MSG_DONTWAIT) < 0 && errno != EAGAIN && errno != EINTR;
}

/* Waits for a connection or for bytes, and says whether there are any. */
int rewiind_server_ready(int socket, int milliseconds)
{
    struct pollfd own = { socket, POLLIN, 0 };
    return poll(&own, 1, milliseconds) > 0;
}

/* Ends a connection, also for a thread that waits for it. */
void rewiind_server_hang_up(int socket)
{
    (void) shutdown(socket, SHUT_RDWR);
}

/* The peer's address: 4 or 16 bytes. */
int rewiind_server_peer(int socket, unsigned char *out, size_t length)
{
    struct sockaddr_storage peer;
    socklen_t size = sizeof(peer);
    if (length < 16 || getpeername(socket, (struct sockaddr *) &peer, &size) != 0) {
        return -1;
    }
    if (peer.ss_family == AF_INET) {
        memcpy(out, &((struct sockaddr_in *) &peer)->sin_addr, 4);
        return 4;
    }
    memcpy(out, &((struct sockaddr_in6 *) &peer)->sin6_addr, 16);
    return peer.ss_family == AF_INET6 ? 16 : -1;
}

/* The IPv4 addresses of this computer that are on a network with others, 5 bytes each: the address, then
 * 1 for Wi-Fi or Ethernet and 0 for others such as bridges. Returns how many. */
int rewiind_server_addresses(unsigned char *out, size_t length)
{
    struct ifaddrs *list, *at;
    size_t count = 0;
    const int wanted = IFF_UP | IFF_RUNNING | IFF_BROADCAST;
    if (getifaddrs(&list) != 0) {
        return 0;
    }
    for (at = list; at != NULL && (count + 1) * 5 <= length; at = at->ifa_next) {
        const char *name = at->ifa_name;
        if (at->ifa_addr == NULL || at->ifa_addr->sa_family != AF_INET || ((int) at->ifa_flags & wanted) != wanted
            || ((int) at->ifa_flags & (IFF_LOOPBACK | IFF_POINTOPOINT)) != 0) {
            continue;
        }
        memcpy(out + count * 5, &((struct sockaddr_in *) at->ifa_addr)->sin_addr, 4);
        out[count * 5 + 4] = strncmp(name, "en", 2) == 0 || strncmp(name, "eth", 3) == 0 || strncmp(name, "wl", 2) == 0;
        count++;
    }
    freeifaddrs(list);
    return (int) count;
}

/* The IPv4 address from which packets go to the world. Connecting such a socket sends nothing. */
int rewiind_server_route(unsigned char *out, size_t length)
{
    struct sockaddr_in to = { 0 }, own;
    socklen_t size = sizeof(own);
    int result = -1, socket_number = socket(AF_INET, SOCK_DGRAM, 0);
    if (socket_number < 0) {
        return -1;
    }
    to.sin_family = AF_INET;
    to.sin_port = htons(9);
    to.sin_addr.s_addr = htonl(0xc0000201); /* 192.0.2.1, which is for examples */
    if (length >= 4 && connect(socket_number, (struct sockaddr *) &to, sizeof(to)) == 0 && getsockname(socket_number, (struct sockaddr *) &own, &size) == 0) {
        memcpy(out, &own.sin_addr, 4);
        result = 0;
    }
    close(socket_number);
    return result;
}

static int copied(char *to, size_t capacity, const unsigned char *from, size_t length)
{
    if (length >= capacity || memchr(from, 0, length) != NULL) {
        return -1;
    }
    memcpy(to, from, length);
    to[length] = 0;
    return 0;
}

/* Opens for reading, never through a symbolic link. `parent` is an open folder, or -1 for a whole path.
 * Failures are the negative error number. */
int rewiind_server_open(int parent, const unsigned char *name, size_t length, int is_folder)
{
    char path[4096];
    int file;
    if (copied(path, sizeof(path), name, length) != 0) {
        return -EINVAL;
    }
    file = openat(parent < 0 ? AT_FDCWD : parent, path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK | (is_folder ? O_DIRECTORY : 0));
    return file < 0 ? -errno : file;
}

/* What is wrong with who may change a file: nothing (0), it is another user's (1), others may write (2),
 * its access list may let others write (3), or a negative error number. */
static int unsafe_owner(const struct stat *about)
{
    return about->st_uid != geteuid() ? 1 : (about->st_mode & (S_IWGRP | S_IWOTH)) != 0 ? 2 : 0;
}

int rewiind_server_unsafe(int file)
{
    struct stat about;
    int problem;
    if (fstat(file, &about) != 0) {
        return -errno;
    }
    problem = unsafe_owner(&about);
#ifdef __APPLE__
    if (problem == 0) {
        acl_t list = acl_get_fd_np(file, ACL_TYPE_EXTENDED);
        if (list != NULL) {
            acl_free(list);
            return 3;
        }
        if (errno != ENOENT) {
            return -errno;
        }
    }
#endif
    return problem;
}

/* An entry of a folder: absent (-1), fine (0), 1 to 3 as above, a symbolic link (4), of another kind than
 * asked for (5), or an error number above 1000. */
int rewiind_server_entry(int parent, const unsigned char *name, size_t length, int is_folder)
{
    char path[1024];
    struct stat about;
    int problem;
    if (copied(path, sizeof(path), name, length) != 0) {
        return 1000 + EINVAL;
    }
    if (fstatat(parent, path, &about, AT_SYMLINK_NOFOLLOW) != 0) {
        return errno == ENOENT ? -1 : 1000 + errno;
    }
    if (S_ISLNK(about.st_mode)) {
        return 4;
    }
    if (is_folder ? !S_ISDIR(about.st_mode) : !S_ISREG(about.st_mode)) {
        return 5;
    }
    problem = unsafe_owner(&about);
#ifdef __APPLE__
    if (problem == 0 && !is_folder) {
        int file = openat(parent, path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
        if (file < 0) {
            return 1000 + errno;
        }
        problem = rewiind_server_unsafe(file);
        close(file);
        if (problem < 0) {
            return 1000 - problem;
        }
    }
#endif
    return problem;
}
#endif
