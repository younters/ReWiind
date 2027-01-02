// How a hosted site's page and its phones find each other (docs/web-demo.md): a WebSocket each to the page's own
// room, in place of the mailbox of `rewiind serve --phone`. The page makes the room's name and secrets, and
// only its QR code has them.
import { qrPicture } from "./qr.mjs";

const PING_MS = 30_000, SLOW_MS = 10_000;
const REFUSED = 4403, REPLACED = 4001, NO_ROOM = 4404, FULL = 4409, BAD = 4400;
const FINAL = new Set([REFUSED, REPLACED, NO_ROOM, FULL, BAD]);
// Says a device's address as the internet sees it, for networks that hide the local one.
export const ICE_SERVERS = [{ urls: "stun:stun.cloudflare.com:3478" }];

const failure = (message, status) => Object.assign(new Error(message), { status });

function secret() {
    const bytes = crypto.getRandomValues(new Uint8Array(16));
    return btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
}
const isSecret = text => typeof text === "string" && /^[A-Za-z0-9_-]{22}$/.test(text);

/**
 * A link to a room that connects again by itself. `hello` makes the greeting, and `welcomed` gets each answer.
 * Resolves once the room let it in; rejects if it did not.
 */
function connect(room, hello, welcomed) {
    const url = new URL(`/phone/${room}`, location.href);
    url.protocol = url.protocol === "http:" ? "ws:" : "wss:";
    const waiting = [], unsent = [];
    let socket, inside = false, ended, wake, beat, heard = 0, tries = 0;

    return new Promise((resolve, reject) => {
        const tell = () => { wake?.(); wake = undefined; };
        const end = error => {
            ended = error;
            clearInterval(beat);
            reject(error);
            tell();
        };
        const again = () => {
            if (ended) return;
            setTimeout(open, Math.min(500 * 2 ** tries++, 15_000));
        };
        const link = {
            async send(message) {
                if (ended) throw ended;
                if (inside && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message));
                // Old input is worth nothing by the time the link is back.
                else if (message.t !== "s" && unsent.length < 64) unsent.push(message);
            },
            async receive() {
                if (!waiting.length && !ended) await new Promise(done => { wake = done; });
                if (waiting.length) return waiting.splice(0);
                throw ended;
            },
            close() {
                end(failure("Closed.", 0));
                socket?.close(1000);
            },
        };
        function open() {
            if (ended) return;
            const own = socket = new WebSocket(url);
            inside = false;
            const late = setTimeout(() => own.close(), SLOW_MS);
            own.onopen = () => {
                own.send(JSON.stringify(hello()));
                heard = performance.now();
            };
            own.onmessage = ({ data }) => {
                heard = performance.now();
                if (own !== socket || data === "pong") return;
                const message = JSON.parse(data);
                if (message.welcome) {
                    clearTimeout(late);
                    inside = true;
                    tries = 0;
                    welcomed(message.welcome);
                    for (const kept of unsent.splice(0)) own.send(JSON.stringify(kept));
                    resolve(link);
                } else if (Array.isArray(message)) {
                    waiting.push(...message);
                    tell();
                }
            };
            own.onclose = ({ code, reason }) => {
                clearTimeout(late);
                if (own !== socket || ended) return;
                inside = false;
                // 410 has the page open another room and the phone join anew.
                if (FINAL.has(code)) end(failure(reason || "The room is closed.", 410));
                else if (tries >= 4 && !link.welcome) end(failure("Phone pairing is unavailable right now.", 503));
                else again();
            };
        }
        beat = setInterval(() => {
            if (socket?.readyState !== WebSocket.OPEN) return;
            if (performance.now() - heard > 2.5 * PING_MS) socket.close();
            else socket.send("ping");
        }, PING_MS);
        const first = welcomed;
        welcomed = answer => { link.welcome = answer; first(answer); };
        open();
    });
}

const phonePage = (room, join) => `/remote#${room}.${join}`;

/** Opens the room of this tab, or `saved` again. The answer is as `rewiind serve --phone` gives it, with the link. */
export async function hostRoom(saved, page = phonePage) {
    const kept = isSecret(saved?.room) && isSecret(saved.host) && isSecret(saved.join);
    const room = kept ? saved.room : secret(), host = kept ? saved.host : secret(), join = kept ? saved.join : secret();
    const link = await connect(room, () => ({ role: "host", host, join }), () => {});
    const url = new URL(page(room, join), location.href).href;
    return { room, host, join, url, qr: qrPicture(url), peers: link.welcome.peers, iceServers: ICE_SERVERS, link };
}

/** Joins a room as a phone. `alive` says whether the input channel works, which a new link then leaves alone. */
export async function joinRoom({ room, join, saved, name, alive, joined }) {
    if (!isSecret(room) || !isSecret(join)) throw failure("This link is incomplete. Scan the code on the computer again.", 400);
    let { peer, token } = saved ?? {};
    return connect(room, () => ({ role: "phone", join, peer, token, name, quiet: alive() }), answer => {
        ({ peer, token } = answer);
        joined(answer);
    });
}
