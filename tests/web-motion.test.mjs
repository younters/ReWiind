import assert from "node:assert/strict";
import test from "node:test";
import { WheelTurn } from "../web/motion.mjs";

const points = (timeStamp, deltaY) => ({ timeStamp, deltaX: 0, deltaY, deltaMode: 0, wheelDeltaY: -3 * deltaY });

test("a slow step of a wheel turns the Remote as far as a whole one", t => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    let changes = 0;
    const wheel = new WheelTurn(() => changes++);
    wheel.add({ timeStamp: 0, deltaX: 0, deltaY: -100, deltaMode: 0, wheelDeltaY: 120 });
    assert.equal(wheel.degrees, 22);
    wheel.clear();
    wheel.add({ timeStamp: 1000, deltaX: 0, deltaY: 1, deltaMode: 1 });
    assert.equal(wheel.degrees, -22);
    wheel.clear();
    // Told as a few points, one after the other.
    for (const [at, degrees] of [[2000, 22], [2090, 44], [2400, 66], [2700, 88], [3000, 90]]) {
        wheel.add(points(at, -4.000244140625));
        t.mock.timers.tick(50);
        assert.ok(Math.abs(wheel.degrees - degrees) < 1e-9);
    }
    assert.equal(changes, 5);
});

test("two fingers on a trackpad turn the Remote by their points", t => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const wheel = new WheelTurn(() => assert.fail("a scroll is no step"));
    let at = 1000, sum = 0;
    const move = (delta, pause) => {
        wheel.add(points(at, -delta));
        sum += delta;
        t.mock.timers.tick(pause);
        at += pause;
        assert.equal(wheel.degrees, sum);
    };
    // Its first event comes alone too, and its last ones come slowly.
    for (const delta of [5, 9, 12, 7, 4]) move(delta, 16);
    for (const pause of [30, 60, 90]) move(3, pause);
    move(1, 400);
    move(1, 400);
    // Nothing is left over once the swing has ended.
    wheel.add(points(at, -6));
    wheel.clear();
    t.mock.timers.tick(1000);
    assert.equal(wheel.degrees, 0);
});
