// How a session of several players connects (docs/install.md, "Play together"). The host's page opens a room of the same
// service that phones use, and each guest's page joins it with the link. The room passes on what sets up WebRTC; then
// the game's packets go directly from page to page, over a channel that loses and reorders like the internet itself.
// The session's own protocol (blood/pkg/netplay) expects that. Where networks allow no direct way the room passes on
// the packets too, in few large messages.
import { fromBase64, rtcConfiguration, toBase64 } from "./phone-link.mjs";

const CHANNEL = { ordered: false, maxRetransmits: 0 };
export const GUESTS_MAX = 3;
// The longest packet of the protocol, and what the room takes: characters in a message, and messages in a second.
const PACKET_MAX = 1200, RELAY_CHARACTERS = 30_000, RELAY_PER_SECOND = 70;
const DIRECT_MS = 8000;
const BUFFERED_MAX = 1 << 20;
const SECRET = /^[A-Za-z0-9_-]{22}$/;

/** What the packets of a session begin with: everybody who has the link can make it. */
export async function sessionKey(join) {
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(`rewiind-together ${join}`)));
    return new DataView(digest.buffer).getBigUint64(0).toString();
}

/** The code of a session in `text`: a link, or what comes after its `#`. */
export function sessionCode(text) {
    const [room, join, game] = String(text).trim().split("#").at(-1).replace(/^together=/, "").split(".");
    if (!SECRET.test(room) || !SECRET.test(join ?? "") || (game !== undefined && !/^[A-Za-z0-9]{1,12}$/.test(game))) return;
    return { room, join, game };
}

export const sessionText = ({ room, join }, game) => `together=${room}.${join}${game ? `.${game}` : ""}`;

/** Splits what the console wants to send: for each packet the other side, its length and itself. */
export function* splitPackets(bytes) {
    for (let at = 0; at + 3 <= bytes.length;) {
        const length = bytes[at + 1] << 8 | bytes[at + 2];
        if (at + 3 + length > bytes.length) return;
        yield [bytes[at], bytes.subarray(at + 3, at + 3 + length)];
        at += 3 + length;
    }
}

export function joinPackets(packets) {
    const all = new Uint8Array(packets.reduce((sum, [, bytes]) => sum + 3 + bytes.length, 0));
    let at = 0;
    for (const [peer, bytes] of packets) {
        all.set([peer, bytes.length >> 8, bytes.length & 255], at);
        all.set(bytes, at + 3);
        at += 3 + bytes.length;
    }
    return all;
}

/**
 * The connections of one side. `link` is its place in the room, `send(to, data)` of which the two sides have their own
 * form. `receive(peer, bytes)` gets each packet, and `changed()` hears of every change of `peers`.
 */
function connections({ iceServers, send, receive, changed, lost }) {
    const peers = new Map();
    let relaying;

    function opened(peer, channel) {
        channel.binaryType = "arraybuffer";
        channel.onopen = () => {
            clearTimeout(peer.late);
            peer.channel = channel;
            peer.via = "direct";
            peer.waiting = [];
            changed();
        };
        channel.onmessage = ({ data }) => { if (data instanceof ArrayBuffer && data.byteLength <= PACKET_MAX) receive(peer.number, new Uint8Array(data)); };
        channel.onclose = () => {
            if (peer.channel !== channel) return;
            peer.channel = undefined;
            relay(peer);
        };
    }

    function relay(peer) {
        if (peer.gone || peer.via === "relay") return;
        peer.via = "relay";
        changed();
        relaying ??= setInterval(flush, 1000 / RELAY_PER_SECOND);
    }

    // One message each time, to the others in turn.
    let turn = 0;
    function flush() {
        const waiting = [...peers.values()].filter(peer => peer.via === "relay" && peer.waiting.length);
        if (!waiting.length) return;
        const peer = waiting[turn++ % waiting.length];
        const packets = [];
        let characters = 0;
        // The newest say the most. What does not fit is lost, as on any other way.
        while (peer.waiting.length) {
            const bytes = peer.waiting.pop();
            characters += Math.ceil((bytes.length + 3) / 3) * 4;
            if (characters > RELAY_CHARACTERS) break;
            packets.unshift([0, bytes]);
        }
        peer.waiting = [];
        send(peer.id, { t: "p", b: toBase64(joinPackets(packets)) });
    }

    function connect(peer) {
        const pc = peer.pc = new RTCPeerConnection(rtcConfiguration(iceServers));
        pc.onicecandidate = ({ candidate }) => { if (candidate) send(peer.id, { t: "ice", candidate: candidate.toJSON() }); };
        pc.onconnectionstatechange = () => { if (peer.pc === pc && pc.connectionState === "failed") relay(peer); };
        peer.late = setTimeout(() => { if (!peer.channel) relay(peer); }, DIRECT_MS);
        return pc;
    }

    function drop(peer) {
        peer.gone = true;
        clearTimeout(peer.late);
        peer.channel = undefined;
        peer.pc?.close();
        peers.delete(peer.id);
        lost(peer.number);
        changed();
    }

    return {
        peers,
        add(id, number) {
            const peer = { id, number, via: "connecting", waiting: [] };
            peers.set(id, peer);
            changed();
            return peer;
        },
        drop,
        async offer(peer) {
            const pc = connect(peer);
            opened(peer, pc.createDataChannel("game", CHANNEL));
            await pc.setLocalDescription(await pc.createOffer());
            send(peer.id, { t: "offer", sdp: pc.localDescription.sdp });
        },
        // Whatever comes through the room: nothing in it is trusted.
        async hear(peer, data) {
            if (!data || typeof data !== "object") return;
            if (data.t === "p" && typeof data.b === "string" && data.b.length <= RELAY_CHARACTERS) {
                relay(peer);
                for (const [, bytes] of splitPackets(fromBase64(data.b))) if (bytes.length <= PACKET_MAX) receive(peer.number, bytes);
            } else if (data.t === "offer" && typeof data.sdp === "string") {
                peer.pc?.close();
                const pc = connect(peer);
                pc.ondatachannel = ({ channel }) => opened(peer, channel);
                await pc.setRemoteDescription({ type: "offer", sdp: data.sdp });
                await pc.setLocalDescription(await pc.createAnswer());
                send(peer.id, { t: "answer", sdp: pc.localDescription.sdp });
            } else if (data.t === "answer" && typeof data.sdp === "string") await peer.pc?.setRemoteDescription({ type: "answer", sdp: data.sdp });
            else if (data.t === "ice" && data.candidate) await peer.pc?.addIceCandidate(data.candidate);
            else if (data.t === "bye") drop(peer);
        },
        send(number, bytes) {
            for (const peer of peers.values()) {
                if (peer.number !== number) continue;
                if (peer.channel?.readyState === "open") {
                    if (peer.channel.bufferedAmount < BUFFERED_MAX) peer.channel.send(bytes.slice());
                } else if (peer.via === "relay" && peer.waiting.length < 64) peer.waiting.push(bytes.slice());
            }
        },
        close() {
            clearInterval(relaying);
            for (const peer of [...peers.values()]) {
                peer.gone = true;
                clearTimeout(peer.late);
                peer.pc?.close();
            }
            peers.clear();
        },
    };
}

/** Opens a session's room. Guests get the numbers from 1, in the order in which they come. */
export async function hostSession({ hostRoom, receive, changed, lost, failed }) {
    const room = await hostRoom();
    let next = 1, closed = false;
    const send = (to, data) => room.link.send({ to, data }).catch(() => {});
    const own = connections({ iceServers: room.iceServers, send, receive, changed, lost });
    (async () => {
        while (!closed) {
            let messages;
            try { messages = await room.link.receive(); } catch (error) { if (!closed) failed(error); return; }
            for (const { from, data } of messages) {
                let peer = own.peers.get(from);
                if (data?.t === "join") {
                    // One that had only lost the room for a moment is still connected.
                    if (peer?.channel?.readyState === "open") continue;
                    if (!peer) {
                        if (own.peers.size >= GUESTS_MAX || next > 255) { send(from, { t: "full" }); continue; }
                        peer = own.add(from, next++);
                    }
                    own.offer(peer).catch(error => console.warn("session", error));
                } else if (data?.t === "leave") { if (peer && !peer.channel) own.drop(peer); } else if (peer) own.hear(peer, data).catch(error => console.warn("session", error));
            }
        }
    })();
    return {
        code: { room: room.room, join: room.join },
        peers: () => [...own.peers.values()].map(({ number, via }) => ({ number, via })),
        send: own.send,
        close() { closed = true; own.close(); room.link.close(); },
    };
}

/** Joins a session. The host has the number 0. */
export async function joinSession({ joinRoom, iceServers, code, receive, changed, lost, failed }) {
    let closed = false, own;
    const link = await joinRoom({
        room: code.room, join: code.join, name: "Player", alive: () => [...own?.peers.values() ?? []].some(peer => peer.channel), joined: () => {},
    });
    const send = (_, data) => link.send(data).catch(() => {});
    own = connections({ iceServers, send, receive, changed, lost });
    const host = own.add("host", 0);
    (async () => {
        while (!closed) {
            let messages;
            // The room is only needed until the two are connected.
            try { messages = await link.receive(); } catch (error) { if (!closed && !host.channel) failed(error); return; }
            for (const { data } of messages) {
                if (data?.t === "full") failed(new Error("All four players are there already."));
                else own.hear(host, data).catch(error => console.warn("session", error));
            }
        }
    })();
    return {
        peers: () => [...own.peers.values()].map(({ number, via }) => ({ number, via })),
        send: own.send,
        close() { closed = true; send("host", { t: "bye" }); own.close(); link.close(); },
    };
}
