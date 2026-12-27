// This computer's IPv4 networks that are up, without tunnels, for the search of phones (spec 06c section 5).
#if !defined(__wasm__)
#define _DEFAULT_SOURCE
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdint.h>
#include <sys/socket.h>

// Writes the address and the netmask of each into `out`, for `room` of them at most. Returns how many.
int32_t alchemii_desktop_networks(uint32_t *out, int32_t room) {
    struct ifaddrs *first = 0;
    int32_t count = 0;
    if (getifaddrs(&first) != 0) return 0;
    for (struct ifaddrs *at = first; at && count < room; at = at->ifa_next) {
        if (!(at->ifa_flags & IFF_UP) || at->ifa_flags & IFF_POINTOPOINT) continue;
        if (!at->ifa_addr || !at->ifa_netmask || at->ifa_addr->sa_family != AF_INET) continue;
        out[count * 2] = ntohl(((struct sockaddr_in *)at->ifa_addr)->sin_addr.s_addr);
        out[count * 2 + 1] = ntohl(((struct sockaddr_in *)at->ifa_netmask)->sin_addr.s_addr);
        count++;
    }
    freeifaddrs(first);
    return count;
}
#endif
