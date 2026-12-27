// The browser's port resolver (gamepads.mjs) against the vectors the Rust resolver checks.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { readPorts, resolvePorts } from "../../cli/web/gamepads.mjs";

const vectors = JSON.parse(readFileSync(new URL("./ports-vectors.json", import.meta.url), "utf8"));
for (const vector of vectors) {
    const live = {
        ...vector.live,
        gamepads: vector.live.gamepads.map(name => name === null ? null : { name }),
    };
    const got = resolvePorts(readPorts(vector.ports), live);
    assert.deepEqual(got, vector.expect, vector.name);
}
// An older controller_slots list reads as explicit gamepads.
assert.deepEqual(readPorts(undefined, ["", "Pad"]).remote[1], { gamepad: "Pad", nth: 0 });
console.log(`ports: ${vectors.length} vectors match`);
