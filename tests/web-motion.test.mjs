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

test("a wheel that says 40 points a step turns the Remote by whole steps", t => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const wheel = new WheelTurn(() => assert.fail("it turned as far at once"));
    for (const [at, delta, degrees] of [[1000, -40, 22], [1300, -40, 44], [1600, 80, 0], [1900, 40, -22]]) {
        wheel.add(points(at, delta));
        assert.equal(wheel.degrees, degrees);
        t.mock.timers.tick(300);
        assert.equal(wheel.degrees, degrees);
    }
    wheel.clear();
    // With another scale on the screen, the event alone tells that it is a wheel.
    for (const at of [3000, 3010]) wheel.add({ timeStamp: at, deltaX: 0, deltaY: -32, deltaMode: 0, wheelDeltaY: 120 });
    assert.equal(wheel.degrees, 44);
});

test("a trackpad event of 40 points in a stream is no step", t => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const wheel = new WheelTurn(() => assert.fail("a scroll is no step"));
    for (const [at, delta, degrees] of [[1000, 5, 5], [1016, 40, 45], [1032, 2, 47]]) {
        wheel.add(points(at, -delta));
        assert.equal(wheel.degrees, degrees);
    }
    wheel.clear();
    // As the first one it turns as far as a step, and by the rest once another follows.
    wheel.add(points(2000, -40));
    assert.equal(wheel.degrees, 22);
    wheel.add(points(2016, -3));
    assert.equal(wheel.degrees, 43);
    t.mock.timers.tick(1000);
    assert.equal(wheel.degrees, 43);
    wheel.clear();
    wheel.add(points(4000, -80));
    wheel.clear();
    wheel.add(points(4010, -1));
    assert.equal(wheel.degrees, 1);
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
