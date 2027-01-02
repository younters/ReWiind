// The C interface of blood/pkg/peers over libdatachannel: one WebSocket to the room in which players meet, and a
// connection to each of them. What happens on the library's threads waits in one list, which the caller empties.
// Everything here comes from other computers, so the list and its messages have fixed limits.
#include <rtc/rtc.hpp>

#include <cstdint>
#include <cstring>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <string>

#ifdef _WIN32
#include <windows.h>

#include <wincrypt.h>
#else
#include <unistd.h>
#endif

namespace {

// As `Event` of blood/pkg/peers/library.blood numbers them.
enum Kind : int32_t { Opened = 0, Text = 1, Packet = 2, Closed = 3, Description = 4, Candidate = 5 };

constexpr size_t MOST_EVENTS = 4096;
constexpr size_t LONGEST_PACKET = 1200, LONGEST_TEXT = 256 * 1024;
constexpr size_t MOST_UNSENT = 1 << 20;

struct Event {
    int32_t id;
    Kind kind;
    std::string bytes;
};

struct Peer {
    std::shared_ptr<rtc::WebSocket> socket;
    std::shared_ptr<rtc::PeerConnection> connection;
    std::shared_ptr<rtc::DataChannel> channel;
};

struct Shared {
    std::mutex lock;
    std::deque<Event> events;
    std::map<int32_t, Peer> peers;
    int32_t next = 1;
};

// Never destroyed: a thread of the library can still be there when the program ends.
Shared &shared() {
    static Shared *own = new Shared;
    return *own;
}

void tell(int32_t id, Kind kind, std::string bytes = {}) {
    Shared &own = shared();
    std::lock_guard held(own.lock);
    // Packets may be lost. The rest is little, unless the other side means harm.
    if (own.events.size() >= (kind == Packet ? MOST_EVENTS / 2 : MOST_EVENTS)) return;
    own.events.push_back({id, kind, std::move(bytes)});
}

std::string certificates() {
#ifdef _WIN32
    std::string all;
    if (HCERTSTORE store = CertOpenSystemStoreW(0, L"ROOT")) {
        for (PCCERT_CONTEXT one = nullptr; (one = CertEnumCertificatesInStore(store, one));) {
            DWORD length = 0;
            const DWORD form = CRYPT_STRING_BASE64HEADER;
            if (!CryptBinaryToStringA(one->pbCertEncoded, one->cbCertEncoded, form, nullptr, &length)) continue;
            std::string text(length, '\0');
            if (CryptBinaryToStringA(one->pbCertEncoded, one->cbCertEncoded, form, text.data(), &length)) all.append(text, 0, length);
        }
        CertCloseStore(store, 0);
    }
    return all;
#else
    for (const char *place : {"/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/ca-bundle.pem"})
        if (access(place, R_OK) == 0) return place;
    return {};
#endif
}

void follow(int32_t id, const std::shared_ptr<rtc::DataChannel> &channel) {
    channel->onOpen([id] { tell(id, Opened); });
    channel->onClosed([id] { tell(id, Closed); });
    channel->onMessage(
        [id](rtc::binary bytes) { if (bytes.size() <= LONGEST_PACKET) tell(id, Packet, {reinterpret_cast<const char *>(bytes.data()), bytes.size()}); },
        [](rtc::string) {});
}

std::string text_of(const uint8_t *bytes, uint64_t length) { return {reinterpret_cast<const char *>(bytes), static_cast<size_t>(length)}; }

Peer peer_of(int32_t id) {
    Shared &own = shared();
    std::lock_guard held(own.lock);
    const auto found = own.peers.find(id);
    return found == own.peers.end() ? Peer{} : found->second;
}

int32_t keep(Peer peer, int32_t id) {
    Shared &own = shared();
    std::lock_guard held(own.lock);
    own.peers[id] = std::move(peer);
    return id;
}

int32_t number() {
    Shared &own = shared();
    std::lock_guard held(own.lock);
    return own.next++;
}

// What another computer sent can have any fault, and nothing may leave an interface of C as an exception.
template <typename F> int32_t guarded(F action) {
    try { return action(); } catch (...) { return -1; }
}

}

extern "C" {

// Opens a WebSocket as a page of `site` does, and gives its number. -2 if this computer has no certificates to check the
// other side with.
int32_t rewiind_peers_socket(const uint8_t *address, uint64_t length, const uint8_t *site, uint64_t site_length) {
    return guarded([&] {
        const std::string url = text_of(address, length);
        rtc::WebSocket::Configuration settings;
        if (url.rfind("wss:", 0) == 0) {
            const std::string known = certificates();
            if (known.empty()) return -2;
            settings.caCertificatePemFile = known;
        }
        settings.connectionTimeout = std::chrono::seconds(10);
        settings.pingInterval = std::chrono::seconds(20);
        settings.maxOutstandingPings = 2;
        settings.maxMessageSize = LONGEST_TEXT;
        const int32_t id = number();
        Peer peer;
        peer.socket = std::make_shared<rtc::WebSocket>(settings);
        peer.socket->onOpen([id] { tell(id, Opened); });
        peer.socket->onClosed([id] { tell(id, Closed); });
        peer.socket->onMessage([](rtc::binary) {}, [id](rtc::string text) { if (text.size() <= LONGEST_TEXT) tell(id, Text, std::move(text)); });
        keep(peer, id);
        peer.socket->open(url, {{"Origin", text_of(site, site_length)}});
        return id;
    });
}

// Makes a connection to another player. With `offers` this side opens the channel for packets.
int32_t rewiind_peers_connect(const uint8_t *server, uint64_t length, int32_t offers) {
    return guarded([&] {
        rtc::Configuration settings;
        if (length != 0) settings.iceServers.emplace_back(text_of(server, length));
        const int32_t id = number();
        Peer peer;
        peer.connection = std::make_shared<rtc::PeerConnection>(settings);
        peer.connection->onLocalDescription([id](rtc::Description own) { tell(id, Description, own.typeString() + "\n" + std::string(own)); });
        peer.connection->onLocalCandidate([id](rtc::Candidate own) { tell(id, Candidate, own.mid() + "\n" + own.candidate()); });
        peer.connection->onStateChange([id](rtc::PeerConnection::State state) { if (state == rtc::PeerConnection::State::Failed) tell(id, Closed); });
        peer.connection->onDataChannel([id](std::shared_ptr<rtc::DataChannel> channel) {
            {
                Shared &own = shared();
                std::lock_guard held(own.lock);
                const auto found = own.peers.find(id);
                if (found == own.peers.end() || found->second.channel) return;
                found->second.channel = channel;
            }
            follow(id, channel);
            if (channel->isOpen()) tell(id, Opened);
        });
        keep(peer, id);
        if (offers) {
            rtc::DataChannelInit init;
            init.reliability.unordered = true;
            init.reliability.maxRetransmits = 0;
            peer.channel = peer.connection->createDataChannel("game", init);
            follow(id, peer.channel);
            keep(peer, id);
        }
        return id;
    });
}

// Takes the other side's description. An offer is answered with an event of its own.
int32_t rewiind_peers_describe(int32_t id, const uint8_t *text, uint64_t length, int32_t is_offer) {
    return guarded([&] {
        const Peer peer = peer_of(id);
        if (!peer.connection) return -1;
        peer.connection->setRemoteDescription(rtc::Description(text_of(text, length), is_offer ? "offer" : "answer"));
        return 0;
    });
}

int32_t rewiind_peers_candidate(int32_t id, const uint8_t *text, uint64_t length, const uint8_t *part, uint64_t part_length) {
    return guarded([&] {
        const Peer peer = peer_of(id);
        if (!peer.connection) return -1;
        peer.connection->addRemoteCandidate(rtc::Candidate(text_of(text, length), text_of(part, part_length)));
        return 0;
    });
}

// Sends a text through a WebSocket or a packet to a player. 1 if it went, and 0 if it is lost.
int32_t rewiind_peers_send(int32_t id, const uint8_t *bytes, uint64_t length) {
    return guarded([&] {
        const Peer peer = peer_of(id);
        if (peer.socket) return peer.socket->isOpen() && peer.socket->send(text_of(bytes, length)) ? 1 : 0;
        if (!peer.channel || !peer.channel->isOpen() || peer.channel->bufferedAmount() > MOST_UNSENT) return 0;
        peer.channel->send(reinterpret_cast<const std::byte *>(bytes), static_cast<size_t>(length));
        return 1;
    });
}

// The next event: its length, with its kind and whose it is in `about`. -1 without one. The rest of one that is longer
// than `room` is lost.
int64_t rewiind_peers_next(uint8_t *out, uint64_t room, int32_t *about, uint64_t) {
    Shared &own = shared();
    std::lock_guard held(own.lock);
    if (own.events.empty()) return -1;
    const Event one = std::move(own.events.front());
    own.events.pop_front();
    const size_t length = std::min(one.bytes.size(), static_cast<size_t>(room));
    std::memcpy(out, one.bytes.data(), length);
    about[0] = one.kind;
    about[1] = one.id;
    return static_cast<int64_t>(length);
}

// Ends a WebSocket or a connection. Nothing more is told of it.
void rewiind_peers_close(int32_t id) {
    Peer peer;
    {
        Shared &own = shared();
        std::lock_guard held(own.lock);
        const auto found = own.peers.find(id);
        if (found == own.peers.end()) return;
        peer = std::move(found->second);
        own.peers.erase(found);
        std::erase_if(own.events, [&](const Event &one) { return one.id == id; });
    }
    guarded([&] {
        if (peer.channel) { peer.channel->resetCallbacks(); peer.channel->close(); }
        if (peer.connection) { peer.connection->resetCallbacks(); peer.connection->close(); }
        if (peer.socket) { peer.socket->resetCallbacks(); peer.socket->close(); }
        return 0;
    });
}

}
