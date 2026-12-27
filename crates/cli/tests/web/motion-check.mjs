// Spec 06 section 7.5 check 2: the swing follower fed a synthetic flick and a slow move meets
// the expected scale, and releasing the key returns to rest at once.
// Usage: node motion-check.mjs WEB_DIR
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const { RemoteMotion } = await import(pathToFileURL(resolve(process.argv[2], "motion.mjs")).href);
const assert = (condition, message) => { if (!condition) throw new Error(message); };

// A 0.25 picture-height move (0.25 m at strength 1) over `ms`, written every 4 ms.
function move(ms, direction) {
    const motion = new RemoteMotion(0);
    const low = [0, 0, 1], high = [0, 0, 1];
    let t = 0;
    for (; t <= ms + 300; t += 4) {
        const d = 0.25 * Math.min(1, t / ms);
        const { remote } = motion.update(t, { remoteTarget: direction.map(axis => axis * d) });
        remote.forEach((value, axis) => { low[axis] = Math.min(low[axis], value); high[axis] = Math.max(high[axis], value); });
    }
    return { low, high, motion, t };
}

const right = move(60, [1, 0]);
assert(right.low[0] === -3, `a fast flick right reads toward the right and clamps: ${right.low}`);
assert(right.high[1] > 0.65 && right.high[1] < 0.85, `the arm pull peaks near 0.75 g: ${right.high}`);
const up = move(60, [0, 1]);
assert(up.high[2] === 3, `a fast flick up reads toward the buttons and clamps: ${up.high}`);
const slow = move(400, [1, 0]);
const largest = Math.max(...slow.low.map((value, axis) => Math.abs(value - [0, 0, 1][axis])),
    ...slow.high.map((value, axis) => Math.abs(value - [0, 0, 1][axis])));
assert(largest < 0.7, `the same move over 400 ms stays under 0.7 g: ${slow.low} ${slow.high}`);

const held = new RemoteMotion(0);
held.update(0, { remoteTarget: [0, 0] });
held.update(20, { remoteTarget: [0.2, 0.2] });
const moving = held.update(30, { remoteTarget: [0.2, 0.2] }).remote;
assert(moving.some((value, axis) => value !== [0, 0, 1][axis]), "the swing moves the reading");
const released = held.update(31, {}).remote;
assert(released.join() === "0,0,1", `releasing the key returns to rest at once: ${released}`);
console.log(JSON.stringify({ flick: right, up: up.high, slow: largest }, (key, value) => key === "motion" ? undefined : value));
