import test from "node:test";
import assert from "node:assert/strict";
import { GUESTS_MAX, hostSession, joinPackets, joinSession, sessionCode, sessionKey, sessionText, splitPackets } from "../web/together-link.mjs";

const secrets = { room: "r".repeat(22), join: "j".repeat(22) };

test("a session's link gives its code back, and nothing else does", () => {
    const text = sessionText(secrets, "GABE01");
    assert.deepEqual(sessionCode(`https://example.org/#${text}`), { ...secrets, game: "GABE01" });
    assert.deepEqual(sessionCode(` ${text.replace("together=", "")}\n`), { ...secrets, game: "GABE01" });
    for (const wrong of ["", "together=", `${secrets.room}.short`, `${secrets.room}`, `${secrets.room}.${secrets.join}.<b>`]) assert.equal(sessionCode(wrong), undefined);
});

test("everybody with the link makes the same key", async () => {
    const key = await sessionKey(secrets.join);
    assert.match(key, /^\d+$/);
    assert.equal(await sessionKey(secrets.join), key);
    assert.notEqual(await sessionKey("k".repeat(22)), key);
});

test("packets come apart as they were put together, also when the end is missing", () => {
    const packets = [[1, new Uint8Array([1, 2, 3])], [3, new Uint8Array(700).fill(7)], [0, new Uint8Array()]];
    const all = joinPackets(packets);
    assert.deepEqual([...splitPackets(all)].map(([peer, bytes]) => [peer, [...bytes]]), packets.map(([peer, bytes]) => [peer, [...bytes]]));
    assert.equal([...splitPackets(all.subarray(0, 100))].length, 1);
    assert.equal([...splitPackets(new Uint8Array([1, 255, 255]))].length, 0);
});

// A room that passes messages on as the real one does, and connections that come about only if `direct`.
function meeting(direct) {
    const waiting = new Map(), wakes = new Map();
    const count = { messages: 0, longest: 0 };
    const post = (to, message) => {
        count.messages++;
        count.longest = Math.max(count.longest, JSON.stringify(message).length);
        waiting.set(to, [...waiting.get(to) ?? [], structuredClone(message)]);
        wakes.get(to)?.();
    };
    const link = (name, send) => ({
        send: async message => send(message), close() {},
        async receive() {
            if (!waiting.get(name)?.length) await new Promise(done => wakes.set(name, done));
            return waiting.get(name).splice(0);
        },
    });
    const offers = new Map();
    let next = 0;
    globalThis.RTCPeerConnection = class {
        connectionState = "new";
        close() {}
        createDataChannel() { return this.channel = { readyState: "connecting", bufferedAmount: 0 }; }
        async createOffer() { const sdp = String(next++); offers.set(sdp, this); return { type: "offer", sdp }; }
        async createAnswer() { return { type: "answer", sdp: this.remote }; }
        async setLocalDescription(own) { this.localDescription = own; }
        async addIceCandidate() {}
        async setRemoteDescription({ type, sdp }) {
            this.remote = sdp;
            if (type !== "offer" || !direct) return;
            const first = offers.get(sdp).channel, second = { readyState: "open", bufferedAmount: 0 };
            this.ondatachannel({ channel: second });
            const way = (from, to) => { from.send = bytes => setImmediate(() => to.onmessage({ data: bytes.buffer })); };
            way(first, second);
            way(second, first);
            first.readyState = "open";
            first.onopen();
            second.onopen();
        }
    };
    return {
        count,
        hostRoom: async () => ({ ...secrets, iceServers: [], link: link("host", ({ to, data }) => post(to, { from: "host", data })) }),
        joinRoom: name => async () => { post("host", { from: name, data: { t: "join", name } }); return link(name, message => post("host", { from: name, data: message })); },
        hear: (name, data) => post("host", { from: name, data }),
    };
}

const sides = async (room, names) => {
    const got = new Map();
    const links = name => ({ receive: (peer, bytes) => got.set(name, [...got.get(name) ?? [], [peer, ...bytes]]), changed() {}, lost: peer => got.set(`${name} lost`, peer), failed: error => got.set(`${name} failed`, error.message) });
    const host = await hostSession({ ...links("host"), hostRoom: room.hostRoom });
    const guests = [];
    for (const name of names) guests.push(await joinSession({ ...links(name), joinRoom: room.joinRoom(name), iceServers: [], code: secrets }));
    await new Promise(done => setTimeout(done, 30));
    return { host, guests, got };
};

test("guests connect directly, and the host tells them apart", async () => {
    const room = meeting(true);
    const { host, guests, got } = await sides(room, ["a", "b"]);
    const before = room.count.messages;
    host.send(2, new Uint8Array([9]));
    guests[0].send(0, new Uint8Array([5]));
    await new Promise(done => setTimeout(done, 20));
    assert.deepEqual(got.get("b"), [[0, 9]]);
    assert.deepEqual(got.get("host"), [[1, 5]]);
    assert.equal(got.get("a"), undefined);
    assert.equal(room.count.messages, before);
    guests[0].close();
    await new Promise(done => setTimeout(done, 20));
    assert.equal(got.get("host lost"), 1);
    host.close();
});

test("more guests than places are told so", async () => {
    const { host, got } = await sides(meeting(true), ["a", "b", "c", "d"]);
    assert.equal(host.peers().length, GUESTS_MAX);
    assert.match(got.get("d failed"), /four players/);
    host.close();
});

test("without a direct way the room passes packets on, in few messages", async t => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const room = meeting(false);
    const opening = hostSession({ hostRoom: room.hostRoom, receive: (_, bytes) => heard.push(...bytes), changed() {}, lost() {}, failed() {} });
    const heard = [], host = await opening;
    const guest = await joinSession({ joinRoom: room.joinRoom("a"), iceServers: [], code: secrets, receive() {}, changed() {}, lost() {}, failed() {} });
    const pause = () => new Promise(done => setImmediate(done));
    for (let i = 0; i < 10; i++) await pause();
    assert.equal(guest.peers()[0].via, "connecting");
    t.mock.timers.tick(9000);
    t.mock.timers.reset();
    assert.equal(guest.peers()[0].via, "relay");
    const before = room.count.messages;
    for (let i = 0; i < 60; i++) guest.send(0, new Uint8Array(1100).fill(i));
    await new Promise(done => setTimeout(done, 100));
    assert.ok(room.count.messages - before <= 4 && room.count.longest < 32 * 1024);
    // The newest are there. What did not fit is lost, like on any way.
    assert.ok(heard.includes(59) && !heard.includes(0));
    // Nothing that comes through the room can do harm.
    for (const wrong of [null, 5, { t: "p", b: "!" }, { t: "p", b: "AAAA" }, { t: "offer" }, { t: "ice", candidate: {} }, { t: "answer", sdp: 4 }]) room.hear("a", wrong);
    await new Promise(done => setTimeout(done, 20));
    assert.equal(host.peers().length, 1);
    guest.close();
    host.close();
});
