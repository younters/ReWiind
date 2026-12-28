// IPv4 interfaces for discovery of a local phone.
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <iphlpapi.h>
#include <stdlib.h>
#include <stdint.h>

int32_t rewiind_desktop_networks(uint32_t *out, int32_t room) {
    ULONG bytes = 16384;
    IP_ADAPTER_ADDRESSES *adapters = NULL;
    DWORD result = ERROR_BUFFER_OVERFLOW;
    for (int attempt = 0; attempt < 3 && result == ERROR_BUFFER_OVERFLOW; ++attempt) {
        free(adapters);
        adapters = malloc(bytes);
        if (!adapters) return 0;
        result = GetAdaptersAddresses(AF_INET, GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER |
                                     GAA_FLAG_SKIP_ANYCAST, NULL, adapters, &bytes);
    }
    int count = 0;
    if (result == NO_ERROR) {
        for (IP_ADAPTER_ADDRESSES *a = adapters; a && count < room; a = a->Next) {
            if (a->OperStatus != IfOperStatusUp || a->IfType == IF_TYPE_TUNNEL || a->IfType == IF_TYPE_PPP ||
                a->IfType == IF_TYPE_SOFTWARE_LOOPBACK) continue;
            for (IP_ADAPTER_UNICAST_ADDRESS *ip = a->FirstUnicastAddress; ip && count < room; ip = ip->Next) {
                unsigned bits = ip->OnLinkPrefixLength;
                if (bits < 1 || bits > 32 || !ip->Address.lpSockaddr || ip->Address.lpSockaddr->sa_family != AF_INET) continue;
                out[count * 2] = ntohl(((struct sockaddr_in *)ip->Address.lpSockaddr)->sin_addr.s_addr);
                out[count * 2 + 1] = UINT32_MAX << (32 - bits);
                ++count;
            }
        }
    }
    free(adapters);
    return count;
}
