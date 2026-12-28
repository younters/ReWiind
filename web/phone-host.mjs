// Game page side of phone remotes (spec 06b): opens a signalling room, shows its link as a QR
// code, and connects each phone that joins over a direct WebRTC data channel.
import {
    CONTROL_CHANNEL, GAMECUBE, INPUT_CHANNEL, NUNCHUK, PING, PONG, RUMBLE, STATE, decodeState,
    fromBase64, mailbox, neutralState, newer, rooms, rtcConfiguration, withAddress,
} from "./phone-link.mjs";
import { dsuHost } from "./dsu-host.mjs";

const BASE = "/__rewiind/phone/";
const KEY = "rewiind-phone-room";
// A phone that stops sending (locked screen, lost network) has its buttons released.
const STALE_MS = 500;

// `game`: { console: "wii" | "gamecube", title } sent to phones, or undefined on the site's
// home menu (the phones show a Remote). `changed` runs whenever input arrives.
export function phoneHost({ game, changed = () => {}, menu } = {}) {
    const peers = new Map();
    const panel = buildPanel(menu);
    const dsu = dsuHost({ changed, mount: section => panel.body.append(section) });
    let room, link, closed = false;

    async function open() {
        let saved;
        try { saved = JSON.parse(sessionStorage.getItem(KEY) ?? "null"); } catch { /* fresh room */ }
        let opened;
        try {
            if (rooms) opened = await (await rooms()).hostRoom(saved);
            const response = !opened && await fetch(BASE + "room", {
                method: "POST", cache: "no-store",
                headers: { "ReWiind-Phone": "1", "Content-Type": "application/json" },
                body: JSON.stringify(saved ?? {}),
            });
            if (response?.ok) opened = await response.json();
        } catch { /* try the site listener's DSU relay */ }
        if (closed) {
            opened?.link?.close();
            return;
        }
        if (!opened) {
            room = undefined;
            if (await dsu.probe()) panel.unavailable();
            return;
        }
        room = opened;
        try { sessionStorage.setItem(KEY, JSON.stringify({ room: room.room, host: room.host, join: room.join })); } catch { /* optional */ }
        link = room.link ?? mailbox(BASE, { "ReWiind-Room": room.room, "ReWiind-Token": room.host });
        panel.show(room);
        void dsu.probe();
        for (const peer of room.peers) connect(peer.id ?? peer, peer.name ?? "Phone");
        receive();
    }

    async function receive() {
        while (!closed) {
            let messages;
            try {
                messages = await link.receive();
            } catch (error) {
                if (error.status === 403 || error.status === 410) {
                    try { sessionStorage.removeItem(KEY); } catch { /* optional */ }
                    for (const peer of peers.values()) if (peer !== here) drop(peer);
                    if (rooms) for (const id of peers.keys()) if (id !== here?.id) peers.delete(id);
                    return open();
                }
                if (!closed) await new Promise(resolve => setTimeout(resolve, 1000));
                continue;
            }
            for (const { from, data } of messages) handle(from, data);
        }
    }

    function send(peer, data) {
        link.send({ to: peer.id, data }).catch(() => {});
    }

    function handle(from, data) {
        if (!data || typeof data !== "object") return;
        const peer = peers.get(from);
        switch (data.t) {
            case "join": connect(from, data.name); break;
            case "answer": peer?.pc?.setRemoteDescription({ type: "answer", sdp: data.sdp }).catch(() => {}); break;
            case "ice": if (data.candidate) peer?.pc?.addIceCandidate(data.candidate).catch(() => {}); break;
            case "s": if (peer && typeof data.b === "string") input(peer, fromBase64(data.b), "relay"); break;
            case "slot": if (peer) choose(peer, data.slot); break;
            case "leave": if (peer) { drop(peer); peers.delete(from); panel.list(peers); } break;
        }
    }

    function freeSlot(except) {
        const used = new Set([...peers.values()].filter(peer => peer !== except).map(peer => peer.slot));
        for (let slot = 0; slot < 4; slot++) if (!used.has(slot)) return slot;
        return 0;
    }

    function choose(peer, slot) {
        if (!Number.isInteger(slot) || slot < 0 || slot > 3) return;
        const other = [...peers.values()].find(known => known !== peer && known.slot === slot);
        if (other) other.slot = peer.slot;
        peer.slot = slot;
        for (const known of peers.values()) sendInfo(known);
        panel.list(peers);
        changed();
    }

    function drop(peer) {
        peer.pc?.close();
        peer.pc = peer.input = peer.control = undefined;
        peer.state = undefined;
        peer.via = "connecting";
        changed();
    }

    function sendInfo(peer) {
        if (peer.control?.readyState !== "open") return;
        peer.control.send(JSON.stringify({
            t: "info", console: game?.console ?? "library", title: game?.title ?? "", player: peer.slot + 1,
        }));
    }

    async function connect(id, name) {
        let peer = peers.get(id);
        if (peer) drop(peer);
        else {
            peer = { id, name: name || "Phone", slot: freeSlot(), via: "connecting", rtt: undefined };
            peers.set(id, peer);
        }
        peer.name = name || peer.name;
        peer.state = undefined;
        peer.last = undefined;
        panel.list(peers);
        const pc = new RTCPeerConnection(rtcConfiguration(room.iceServers));
        peer.pc = pc;
        const inputChannel = pc.createDataChannel("input", INPUT_CHANNEL);
        const control = pc.createDataChannel("control", CONTROL_CHANNEL);
        inputChannel.binaryType = "arraybuffer";
        peer.input = inputChannel;
        peer.control = control;
        inputChannel.onopen = () => {
            peer.via = "direct";
            peer.sentRumble = undefined;
            panel.list(peers);
        };
        inputChannel.onmessage = event => {
            if (!(event.data instanceof ArrayBuffer)) return;
            const bytes = new Uint8Array(event.data);
            if (bytes[0] === PING) {
                bytes[0] = PONG;
                inputChannel.send(bytes);
            } else {
                input(peer, bytes, "direct");
            }
        };
        control.onopen = () => sendInfo(peer);
        control.onmessage = event => {
            try {
                const message = JSON.parse(event.data);
                if (message.t === "rtt" && Number.isFinite(message.ms)) {
                    peer.rtt = message.ms;
                    panel.list(peers);
                } else if (message.t === "slot") {
                    choose(peer, message.slot);
                }
            } catch { /* ignore malformed control messages */ }
        };
        const closedChannel = () => {
            if (peer.pc !== pc) return;
            peer.via = "connecting";
            peer.state = undefined;
            panel.list(peers);
            changed();
        };
        inputChannel.onclose = closedChannel;
        pc.onconnectionstatechange = () => {
            if (pc.connectionState === "failed" || pc.connectionState === "closed") closedChannel();
        };
        pc.onicecandidate = ({ candidate }) => {
            if (!candidate) return;
            const json = candidate.toJSON();
            send(peer, { t: "ice", candidate: json });
            const direct = withAddress(json, room.address);
            if (direct) send(peer, { t: "ice", candidate: direct });
        };
        try {
            await pc.setLocalDescription(await pc.createOffer());
            send(peer, { t: "offer", sdp: pc.localDescription.sdp, iceServers: room.iceServers ?? [] });
        } catch {
            closedChannel();
        }
    }

    function input(peer, bytes, via) {
        if (bytes[0] !== STATE) return;
        const state = decodeState(bytes);
        if (!state || !newer(state.seq, peer.last)) return;
        peer.last = state.seq;
        peer.state = state;
        peer.layout = state.flags & (NUNCHUK | GAMECUBE);
        peer.time = performance.now();
        if (peer.via !== via && via === "relay" && peer.via !== "direct") {
            peer.via = "relay";
            panel.list(peers);
        }
        changed();
    }

    // The controller on this very screen, under the game (home.mjs): its packets come from the page around this one.
    let here;
    function onScreen({ origin, source, data }) {
        if (origin !== location.origin || source !== window.parent || !data?.rewiind || data.type !== "pad") return;
        if (!here) {
            const tell = message => source.postMessage({ rewiind: true, type: "to-pad", ...message }, location.origin);
            here = {
                id: "here", name: "This device", slot: freeSlot(), via: "direct",
                input: { readyState: "open", send: bytes => tell({ bytes }) },
                control: { readyState: "open", send: text => tell({ text }) },
            };
            peers.set(here.id, here);
            panel.list(peers);
        }
        if (data.bytes instanceof Uint8Array) input(here, data.bytes, "direct");
        else if (data.message?.t === "hello") sendInfo(here);
        else if (data.message?.t === "slot") choose(here, data.message.slot);
    }
    if (window.parent !== window) addEventListener("message", onScreen);

    return {
        // The newest state of the phone in each player slot (spec 06 section 2 slot order), or
        // undefined. A phone that has stopped sending holds nothing.
        slots() {
            const slots = [undefined, undefined, undefined, undefined];
            const now = performance.now();
            for (const peer of peers.values()) {
                if (peer.via === "connecting" && !peer.state) continue;
                const fresh = peer.state && now - peer.time < STALE_MS;
                // A stale phone keeps its layout (Nunchuk and GameCube flags) with nothing held;
                // one that has not sent yet has no layout.
                slots[peer.slot] = fresh ? peer.state
                    : { ...neutralState(), flags: peer.layout ?? 0, unknown: peer.layout === undefined };
            }
            return slots;
        },
        // Motors the guest drives: bits 0-3 GameCube ports, bits 4-7 Wii Remotes (RUMBLE).
        rumble(mask) {
            for (const peer of peers.values()) {
                const on = !!(mask & (0x11 << peer.slot));
                if (peer.input?.readyState === "open" && peer.sentRumble !== on) {
                    peer.input.send(new Uint8Array([RUMBLE, Number(on)]));
                    peer.sentRumble = on;
                }
            }
        },
        dsu,
        get available() { return !!room; },
        // For the Rune shell's phone page: the pairing link, its QR code (SVG text) and the
        // phones joined.
        info() {
            return {
                available: !!room,
                anywhere: !!rooms,
                url: room?.url ?? null,
                qr: room?.qr ?? null,
                peers: [...peers.values()].map(peer => ({ slot: peer.slot, name: peer.name, via: peer.via })),
            };
        },
        // Shows or hides the HTML panel (the Rune page draws it instead).
        panelShown(shown) { panel.aside.style.display = shown ? "" : "none"; },
        showCode() { panel.expand(true); },
        showDsu() { panel.expand(true); dsu.open(); },
        start: open,
        close() {
            closed = true;
            removeEventListener("message", onScreen);
            link?.close?.();
            dsu.setSession(false, false);
            for (const peer of peers.values()) drop(peer);
            panel.aside.remove();
        },
    };
}

function element(tag, properties = {}, ...children) {
    const node = Object.assign(document.createElement(tag), properties);
    node.append(...children);
    return node;
}

function buildPanel(menu) {
    const aside = element("aside", { id: "phone-panel", hidden: true });
    aside.setAttribute("aria-label", "Phone controller");
    const toggle = element("button", { type: "button", className: "phone-toggle" }, "Phone controller");
    const qr = element("img", { className: "phone-qr", alt: "QR code that opens the phone controller", width: 200, height: 200 });
    const url = element("a", { className: "phone-url", target: "_blank", rel: "noreferrer" });
    const list = element("ul", { className: "phone-list" });
    const typed = element("p", { className: "phone-note" });
    const qrBody = element("div", {},
        qr,
        element("p", {}, `Scan with your phone's camera. The phone ${rooms ? "works best" : "must be"} on the same Wi-Fi as this computer.`),
        rooms ? "" : element("p", { className: "phone-note" },
            "First time on a phone: it warns that the connection is not private, because this computer made the certificate. Choose ",
            element("b", {}, "Show Details"), " then ", element("b", {}, "visit this website"),
            " (iPhone), or ", element("b", {}, "Advanced"), " then ", element("b", {}, "Proceed"), " (Android)."),
        typed, list);
    const body = element("div", { className: "phone-body" }, qrBody);
    aside.append(toggle, body);
    let expanded = true, connectedOnce = false;
    const expand = value => {
        expanded = value;
        body.hidden = !expanded;
        aside.dataset.expanded = String(expanded);
        toggle.setAttribute("aria-expanded", String(expanded));
    };
    toggle.onclick = () => expand(!expanded);
    // Embedded games keep pairing inside the pause menu, including when WebGPU is unavailable.
    expand(!menu);
    const mount = () => (menu ?? document.body).append(aside);
    if (document.body) mount(); else addEventListener("DOMContentLoaded", mount, { once: true });
    return {
        body,
        aside,
        expand,
        unavailable() {
            qrBody.hidden = true;
            body.querySelector(".dsu").open = true;
            aside.hidden = false;
            aside.dataset.dsuOnly = "true";
            toggle.textContent = "DSU motion app";
            expand(false);
        },
        show(room) {
            qrBody.hidden = false;
            delete aside.dataset.dsuOnly;
            qr.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(room.qr);
            url.href = room.url;
            url.textContent = room.url.split("#")[0];
            typed.replaceChildren("Or open ", url, " on the phone.");
            aside.hidden = false;
        },
        list(peers) {
            const rows = [...peers.values()].sort((a, b) => a.slot - b.slot).map(peer => {
                const how = peer.via === "direct" ? (peer.rtt !== undefined ? `direct, ${Math.round(peer.rtt)} ms round trip` : "direct")
                    : peer.via === "relay" ? rooms ? "through the internet (slower)" : "through this computer (slower)" : "connecting…";
                return element("li", {}, `Player ${peer.slot + 1}: ${peer.name} · ${how}`);
            });
            list.replaceChildren(...rows);
            const connected = [...peers.values()].filter(peer => peer.via !== "connecting").length;
            toggle.textContent = connected ? `Phone controller · ${connected} connected` : "Phone controller";
            if (connected && !connectedOnce) {
                connectedOnce = true;
                expand(false);
            }
        },
    };
}
