import assert from "node:assert/strict";
import { test } from "node:test";
import { Peers, isSecret, same } from "../cloudflare/rooms/peers.mjs";
import { qrCode, qrPicture } from "../web/demo/qr.mjs";
import { linkGame } from "../web/link-game.mjs";

const counter = () => { let next = 0; return () => `id${next++}`; };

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
