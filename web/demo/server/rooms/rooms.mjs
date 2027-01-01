// The meeting point of a game page and its phones (docs/web-demo.md). Each room is one Durable Object, named by
// 128 random bits that only the page and the QR code have, so rooms cannot reach each other. It passes on
// the messages that set up WebRTC. Input goes straight from the phone to the page, and through here only when
// their networks allow no direct way.
import { DurableObject } from "cloudflare:workers";
import { Peers, isSecret, same } from "./peers.mjs";

const HELLO_MS = 15_000;
// How long a phone keeps its place after its connection drops, and a room its phones after everyone left.
const PHONE_GONE_MS = 60_000, ROOM_IDLE_MS = 30 * 60_000;
const MAX_SOCKETS = 12, MAX_MESSAGE = 32 * 1024, MAX_PER_SECOND = 90;
const REFUSED = 4403, REPLACED = 4001, NO_ROOM = 4404, FULL = 4409, BAD = 4400;

export class Room extends DurableObject {
    #rates = new WeakMap();

    constructor(ctx, env) {
        super(ctx, env);
        // Answered without waking the room, so an idle one costs nothing.
        ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
    }

    async fetch(request) {
        if (request.headers.get("Upgrade") !== "websocket") return new Response("Expected a WebSocket.", { status: 426 });
        if (this.ctx.getWebSockets().length >= MAX_SOCKETS) return new Response("Too many connections.", { status: 429 });
        const { 0: client, 1: server } = new WebSocketPair();
        this.ctx.acceptWebSocket(server);
        server.serializeAttachment({ since: Date.now() });
        await this.#wake(HELLO_MS);
        return new Response(null, { status: 101, webSocket: client });
    }

    async webSocketMessage(socket, text) {
        if (typeof text !== "string" || text.length > MAX_MESSAGE || !this.#allowed(socket)) return;
        let message;
        try { message = JSON.parse(text); } catch { return; }
        if (!message || typeof message !== "object") return;
        const who = socket.deserializeAttachment();
        if (who.role === "host") {
            this.#phone(message.to)?.send(JSON.stringify([{ from: "host", data: message.data }]));
        } else if (who.role === "phone") {
            this.#host()?.send(JSON.stringify([{ from: who.peer, data: message }]));
        } else if (message.role === "host") {
            await this.#hostHello(socket, message);
        } else {
            await this.#phoneHello(socket, message);
        }
    }

    async webSocketClose(socket) { await this.#left(socket); }
    async webSocketError(socket) { await this.#left(socket); }

    async alarm() {
        const now = Date.now();
        for (const socket of this.ctx.getWebSockets()) {
            const { role, since } = socket.deserializeAttachment();
            if (!role && now - since >= HELLO_MS) socket.close(REFUSED, "No greeting.");
        }
        const room = await this.#load();
        if (!room) return;
        for (const id of room.peers.forget(now - PHONE_GONE_MS)) this.#tellHost(id, { t: "leave" });
        if (!this.ctx.getWebSockets().length && now - room.touched >= ROOM_IDLE_MS) {
            await this.ctx.storage.deleteAll();
            return;
        }
        await this.#save(room);
        const next = this.ctx.getWebSockets().length ? undefined : ROOM_IDLE_MS;
        const gone = room.peers.anyGone() ? PHONE_GONE_MS : undefined;
        if (next || gone) await this.#wake(Math.min(next ?? Infinity, gone ?? Infinity));
    }

    async #hostHello(socket, { host, join }) {
        if (!isSecret(host) || !isSecret(join)) return socket.close(BAD, "Bad greeting.");
        let room = await this.#load();
        if (room && !(same(room.host, host) && same(room.join, join))) return socket.close(REFUSED, "This room is another page's.");
        room ??= { host, join, peers: new Peers() };
        // The tab's newest page has the room: a title takes over from the menu.
        for (const other of this.ctx.getWebSockets()) {
            if (other !== socket && other.deserializeAttachment().role === "host") {
                other.serializeAttachment({ role: "replaced" });
                other.close(REPLACED, "Another page has this room.");
            }
        }
        socket.serializeAttachment({ role: "host" });
        await this.#save(room);
        socket.send(JSON.stringify({ welcome: { peers: room.peers.present() } }));
    }

    async #phoneHello(socket, { join, peer, token, name, quiet }) {
        const room = await this.#load();
        if (!room) return socket.close(NO_ROOM, "This code has expired. Scan the new one on the computer.");
        if (!same(room.join, join)) return socket.close(REFUSED, "This code is wrong. Scan it again.");
        const found = room.peers.enter(peer, token, String(name ?? "Phone").slice(0, 40), () => crypto.randomUUID());
        if (!found) return socket.close(FULL, "Four phones are already connected.");
        const { known, fresh } = found;
        const before = this.#phone(known.id);
        socket.serializeAttachment({ role: "phone", peer: known.id });
        if (before) {
            before.serializeAttachment({ role: "replaced" });
            before.close(REPLACED, "Connected again.");
        }
        await this.#save(room);
        socket.send(JSON.stringify({ welcome: { peer: known.id, token: known.token } }));
        if (fresh || !quiet) this.#tellHost(known.id, { t: "join", name: known.name });
    }

    async #left(socket) {
        const { role, peer } = socket.deserializeAttachment() ?? {};
        const room = await this.#load();
        if (!room || (role !== "phone" && role !== "host")) return;
        socket.serializeAttachment({ role: "gone" });
        if (role === "phone") room.peers.leave(peer, Date.now());
        await this.#save(room);
        await this.#wake(role === "phone" ? PHONE_GONE_MS : ROOM_IDLE_MS);
    }

    #allowed(socket) {
        const now = Math.floor(Date.now() / 1000);
        const rate = this.#rates.get(socket);
        if (rate?.second !== now) {
            this.#rates.set(socket, { second: now, count: 1 });
            return true;
        }
        return ++rate.count <= MAX_PER_SECOND;
    }

    #host() { return this.ctx.getWebSockets().find(own => own.deserializeAttachment().role === "host"); }
    #phone(id) {
        return id && this.ctx.getWebSockets().find(own => {
            const { role, peer } = own.deserializeAttachment();
            return role === "phone" && peer === id;
        });
    }
    #tellHost(from, data) { this.#host()?.send(JSON.stringify([{ from, data }])); }

    async #load() {
        const kept = await this.ctx.storage.get("room");
        return kept && { ...kept, peers: new Peers(kept.peers) };
    }
    async #save({ host, join, peers }) {
        await this.ctx.storage.put("room", { host, join, peers: peers.list, touched: Date.now() });
    }
    /** Has the alarm ring within `ms`. */
    async #wake(ms) {
        const at = Date.now() + ms, set = await this.ctx.storage.getAlarm();
        if (set === null || set > at) await this.ctx.storage.setAlarm(at);
    }
}

// Only the site's function reaches the rooms, through its binding.
export default { fetch: () => new Response("Not found.", { status: 404 }) };
