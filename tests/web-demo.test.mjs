import assert from "node:assert/strict";
import { test } from "node:test";
import { Peers, isSecret, same } from "../web/demo/server/rooms/peers.mjs";
import { qrCode, qrPicture } from "../web/demo/qr.mjs";
import { linkGame } from "../web/link-game.mjs";
import { download, libraryWithSamples, readCatalog } from "../web/demo/samples.mjs";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const counter = () => { let next = 0; return () => `id${next++}`; };

const games = JSON.parse(readFileSync(new URL("../web/demo/samples/games.json", import.meta.url)));
const samples = games.map((game, i) => {
    const sha256 = createHash("sha256").update(game.slug).digest("hex");
    return { ...game, file: game.slug + "-" + sha256.slice(0, 12) + ".iso", sha256, key: String(i).repeat(64) };
});

test("only the advertised sample files belong in the catalog", () => {
    assert.deepEqual(readCatalog(samples), samples);
    assert.deepEqual(readCatalog(null), []);
    const [one, two] = samples;
    for (const bad of [null, { ...one, file: "../compiler/base.wasm" }, { ...one, key: "broken" },
        { ...one, file: two.file }, { ...one, sha256: two.sha256 }]) {
        assert.deepEqual(readCatalog([bad, two]), [two]);
    }
});

test("an installed sample keeps its title and controls and never crowds out a player's own game", () => {
    const [one] = samples;
    const own = { code: one.code, key: "a".repeat(64), title: "My disc" };
    const installed = { key: one.key, code: one.code, title: "Stored" };
    const shelf = libraryWithSamples([own, installed], samples);
    assert.equal(shelf.length, 4);
    assert.deepEqual(shelf[0], own);
    assert.equal(shelf[1].title, "Stored");
    assert.equal(shelf[1].sample, one);
    assert.equal(shelf[1].pending, false);
    assert.ok(shelf.slice(2).every(game => game.pending));
    assert.ok(libraryWithSamples([own], samples).slice(1).every(game => game.pending));
    assert.deepEqual(libraryWithSamples([own], []), [own]);
});

test("a sample only downloads on request and must match its digest", async t => {
    const fetch = t.mock.method(globalThis, "fetch", async () => new Response("maze"));
    const [, maze] = libraryWithSamples([], readCatalog(samples));
    assert.equal(fetch.mock.callCount(), 0);
    const file = await download(maze.sample);
    assert.equal(file.name, "Mazethingie.iso");
    assert.equal(await file.text(), "maze");
    assert.equal(fetch.mock.calls[0].arguments[0], "./samples/" + maze.sample.file);
    assert.equal(fetch.mock.calls[0].arguments[1].redirect, "error");
    await assert.rejects(download(samples[0]), /didn’t match/);
    fetch.mock.mockImplementation(async () => new Response("missing", { status: 404 }));
    await assert.rejects(download(maze.sample), /try the sample again/);
    fetch.mock.mockImplementation(async () => { throw new TypeError("offline"); });
    await assert.rejects(download(maze.sample), /internet/);
});

test("a phone comes back to its place only with its own token", () => {
    const room = new Peers(), unique = counter();
    const { known, fresh } = room.enter(undefined, undefined, "iPhone", unique);
    assert.equal(fresh, true);
    assert.equal(room.enter(known.id, known.token, "iPhone", unique).fresh, false);
    assert.equal(room.enter(known.id, "wrong", "Stranger", unique).known.id === known.id, false);
    assert.equal(room.list.length, 2);
});

test("a room holds four phones, and one that left makes way", () => {
    const room = new Peers(), unique = counter();
    const first = room.enter(undefined, undefined, "1", unique).known;
    for (const name of ["2", "3", "4"]) room.enter(undefined, undefined, name, unique);
    assert.equal(room.enter(undefined, undefined, "5", unique), undefined);
    room.leave(first.id, 1000);
    assert.ok(room.enter(undefined, undefined, "5", unique));
    assert.equal(room.list.some(own => own.id === first.id), false);
});

test("a phone is forgotten a while after it left", () => {
    const room = new Peers();
    const { known } = room.enter(undefined, undefined, "1", counter());
    room.leave(known.id, 1000);
    assert.deepEqual(room.forget(999), []);
    assert.deepEqual(room.present(), []);
    assert.deepEqual(room.forget(1000), [known.id]);
});

test("secrets are compared whole", () => {
    assert.equal(same("abc", "abc"), true);
    for (const other of ["abd", "ab", "abcd", undefined, null, 3]) assert.equal(same("abc", other), false);
    assert.equal(isSecret("a".repeat(22)), true);
    for (const other of ["a".repeat(21), "a".repeat(21) + "!", 5, undefined]) assert.equal(isSecret(other), false);
});

test("a pairing link fits a small QR code", () => {
    const link = `https://rewiind-demo.pages.dev/remote#${"a".repeat(22)}.${"b".repeat(22)}`;
    assert.equal(qrCode(link).size, 37);
    assert.match(qrPicture(link), /^<\?xml.*<\/svg>$/);
    assert.throws(() => qrCode("x".repeat(214)));
});

test("the game linker refuses what is no module", () => {
    assert.throws(() => linkGame(new Uint8Array(16), { low: 0, high: 0 }, []));
});

test("a phone's GameCube controller moves through the menus as a Remote does", async () => {
    const { GAMECUBE, GAMECUBE_BUTTONS, REMOTE, menuButtons, neutralState } = await import("../web/phone-link.mjs");
    const phone = held => ({ ...neutralState(), flags: GAMECUBE, ...held });
    assert.equal(menuButtons(phone({})), 0);
    assert.equal(menuButtons(phone({ gamecube: GAMECUBE_BUTTONS.a | GAMECUBE_BUTTONS.up | GAMECUBE_BUTTONS.x })), REMOTE.a | REMOTE.up);
    assert.equal(menuButtons(phone({ stick: [10, 128] })), REMOTE.left);
    assert.equal(menuButtons(phone({ stick: [128, 250] })), REMOTE.up);
    assert.equal(menuButtons({ ...neutralState(), remote: REMOTE.two }), REMOTE.two);
});
