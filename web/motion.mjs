// Wii Remote and Nunchuk acceleration computed on the page (spec 06 section 7.2): gravity after
// tilt, shake, and a swing from the mouse or the right stick. Values are in g in the Remote's
// frame: x toward its left, y toward the player, z up out of the buttons.

// Desktop strengths (spec 03f section 5).
const SHAKE_G = 3;
const SHAKE_HZ = 6;
const TILT_MAX = Math.PI / 4;
const TILT_SECONDS = 0.15;

const G0 = 9.80665;
const OMEGA = 25;
const ARM_METRES = 0.6;
const STEP_MS = 1;
const GAP_MS = 100;
const STICK_METRES = 0.3;
// How far a swing upward can bring the Remote toward the sensor bar, and how soon it comes near that.
const REACH = 0.5;
const REACH_KNEE = 0.2;
// How far the wheel can turn the Remote either way, in degrees, and how many steps of that an input record has.
const MOST_ROLL = 90;
const ROLL_STEPS = 127;
// Degrees for a step of a wheel, as on the desktop.
const NOTCH = 22;
// The fewest points a step of a wheel is told as, how long nothing comes before one that stands alone, and how soon
// the next event of a trackpad follows, in milliseconds.
const LEAST_STEP = 3;
const ALONE_MS = 200;
const FOLLOWS_MS = 50;
// The hand is back from there when it is this near.
const BACK = 0.001;
const STICK_CENTRE = 0.2;

export const REMOTE_RANGE = 3;
export const NUNCHUK_RANGE = 2;
export const REST = [0, 0, 1];

const clamp = (value, range) => Math.max(-range, Math.min(range, value));

// A critically damped follower of a target in metres (x right, y up), stepped every 1 ms.
export class Follower {
    constructor(now) {
        this.reset(now);
    }

    reset(now) {
        this.time = now;
        this.target = [0, 0];
        this.position = [0, 0];
        this.velocity = [0, 0];
        this.acceleration = [0, 0];
    }

    // Takes the target sampled at this write and steps up to `now` toward it.
    advance(now, target) {
        this.target = target;
        if (now - this.time > GAP_MS) {
            this.position = [...this.target];
            this.velocity = [0, 0];
            this.acceleration = [0, 0];
            this.time = now;
        }
        for (; this.time + STEP_MS <= now; this.time += STEP_MS) {
            for (let axis = 0; axis < 2; axis++) {
                const a = OMEGA * OMEGA * (this.target[axis] - this.position[axis]) - 2 * OMEGA * this.velocity[axis];
                this.acceleration[axis] = a;
                this.velocity[axis] += a * STEP_MS / 1000;
                this.position[axis] += this.velocity[axis] * STEP_MS / 1000;
            }
        }
    }

    // The swing's added acceleration in g.
    added() {
        const [ax, ay] = this.acceleration;
        const [ux, uy] = this.velocity;
        return [-ax / G0, (ux * ux + uy * uy) / (ARM_METRES * G0), ay / G0];
    }
}

const add = (a, b) => a.map((value, axis) => value + b[axis]);

// One Remote's motion state: tilt and shake (desktop behaviour) and the swing followers.
export class RemoteMotion {
    tilt = 0;
    shakeSeconds = 0;
    remoteSwing;
    nunchukSwing;
    stickSwing;
    reach;
    twist;

    constructor(now = 0) {
        this.time = now;
    }

    // Input for one write: shake and tilt keys, swing targets in metres while the swing keys are
    // held (undefined otherwise), where the wheel has the Remote turned meanwhile in degrees, and the
    // right stick when it may swing.
    update(now, { shake, tiltLeft, tiltRight, remoteTarget, nunchukTarget, turn, stick }) {
        const dt = Math.max(0, (now - this.time) / 1000);
        this.time = now;

        const goal = tiltLeft === tiltRight ? 0 : tiltLeft ? TILT_MAX : -TILT_MAX;
        const step = TILT_MAX / TILT_SECONDS * dt;
        this.tilt = Math.abs(goal - this.tilt) <= step ? goal : this.tilt + Math.sign(goal - this.tilt) * step;
        const [sin, cos] = [Math.sin(this.tilt), Math.cos(this.tilt)];
        let remote = [0, sin, cos];
        if (shake) {
            this.shakeSeconds += dt;
            remote[0] += SHAKE_G * Math.sin(2 * Math.PI * SHAKE_HZ * this.shakeSeconds);
        } else {
            this.shakeSeconds = 0;
        }

        this.remoteSwing = follow(this.remoteSwing, now, remoteTarget);
        this.nunchukSwing = follow(this.nunchukSwing, now, nunchukTarget);
        const stickTarget = !remoteTarget && stick && Math.hypot(...stick) >= STICK_CENTRE
            ? stick.map(value => value * STICK_METRES) : stick && !remoteTarget ? [0, 0] : undefined;
        this.stickSwing = follow(this.stickSwing, now, stickTarget);
        for (const swing of [this.remoteSwing, this.stickSwing]) if (swing) remote = add(remote, swing.added());
        const reach = this.reachOut(now, remoteTarget?.[1] ?? (stickTarget?.[1] || undefined));
        const roll = this.rollTo(now, remoteTarget ? turn ?? 0 : 0);
        if (roll) remote = twisted(remote, roll);
        const nunchuk = this.nunchukSwing ? add(REST, this.nunchukSwing.added()) : REST;
        return {
            remote: remote.map(value => clamp(value, REMOTE_RANGE)),
            nunchuk: nunchuk.map(value => clamp(value, NUNCHUK_RANGE)),
            reach,
            roll,
        };
    }

    // Moves the Remote toward the sensor bar as the swing goes up, which for a mouse on a table is
    // forward, and away from it as it goes down. After the swing it comes back. In metres.
    reachOut(now, upward) {
        if (upward === undefined && !this.reach) return 0;
        const way = upward ?? 0;
        this.reach = follow(this.reach, now, [0, REACH * way / Math.hypot(way, REACH_KNEE)]);
        const metres = this.reach.position[1];
        if (upward !== undefined || Math.abs(metres) >= BACK) return metres;
        this.reach = undefined;
        return 0;
    }

    // Turns the Remote about its length, clockwise for its player, and level again after the swing. In steps
    // of the input record, so that the lights turn exactly as far as the acceleration says.
    rollTo(now, turn) {
        if (!turn && !this.twist) return 0;
        this.twist = follow(this.twist, now, [turn, 0]);
        const roll = Math.round(this.twist.position[0] * ROLL_STEPS / MOST_ROLL);
        if (!turn && !roll && Math.abs(this.twist.velocity[0]) < 1) this.twist = undefined;
        return roll;
    }
}

// What a Remote that is turned by `roll` steps feels of `acceleration`.
function twisted([x, y, z], roll) {
    const angle = roll / ROLL_STEPS * MOST_ROLL * Math.PI / 180;
    const [sin, cos] = [Math.sin(angle), Math.cos(angle)];
    return [x * cos + z * sin, y, z * cos - x * sin];
}

// How far the wheel has the Remote turned during one swing, in degrees clockwise: as what is under the pointer goes,
// right or down. `changed` is called when it turns on its own.
export class WheelTurn {
    degrees = 0;
    #changed;
    #last = -Infinity;
    #notch = false;
    #alone;
    #owed = 0;

    constructor(changed) {
        this.#changed = changed;
    }

    // Some browsers tell a wheel's step in points too: a slow one as a few, and others as 40. Fingers on a trackpad send a
    // stream of events, so a step is one that stands alone. Until that is sure, it turns by no more than either says.
    add(event) {
        const { turn, whole } = wheelTurn(event), quiet = event.timeStamp - this.#last;
        const first = quiet >= (this.#notch ? FOLLOWS_MS : ALONE_MS);
        const step = whole || (Math.abs(turn) < NOTCH ? Math.sign(turn) * NOTCH : turn);
        clearTimeout(this.#alone);
        this.#last = event.timeStamp;
        this.#notch = false;
        this.#by(this.#owed);
        this.#owed = 0;
        if (!first || Math.abs(turn) < LEAST_STEP || step === turn) return this.#by(turn);
        const sure = Math.abs(turn) < Math.abs(step) ? turn : step;
        this.#by(sure);
        this.#owed = turn - sure;
        this.#alone = setTimeout(() => {
            this.#notch = true;
            this.#owed = 0;
            if (step === sure) return;
            this.#by(step - sure);
            this.#changed();
        }, FOLLOWS_MS);
    }

    clear() {
        clearTimeout(this.#alone);
        this.#owed = 0;
        this.degrees = 0;
    }

    #by(turn) {
        this.degrees = clamp(this.degrees + turn, MOST_ROLL);
    }
}

// `turn` is in degrees, and `whole` too if the event can also be a wheel's whole steps.
function wheelTurn(event) {
    // Firefox tells lines only to a page that asks for the mode first.
    const mode = event.deltaMode;
    let whole = 0;
    const along = (delta, steps = 0) => {
        // `steps` has 120 for each step of a wheel, and 3 for each point of a trackpad. So a wheel with 40 points a step
        // looks like a trackpad.
        if (steps && steps % 120 === 0) {
            const turn = NOTCH * steps / 120;
            if (Math.abs(steps) !== 3 * Math.abs(delta)) return turn;
            whole += turn;
        }
        if (!delta || !mode) return delta ? -delta : 0;
        return -Math.sign(delta) * Math.max(NOTCH, Math.abs(delta) * (mode === 1 ? NOTCH / 3 : MOST_ROLL));
    };
    const turn = along(event.deltaX, event.wheelDeltaX) + along(event.deltaY, event.wheelDeltaY);
    return { turn, whole };
}

// A follower exists while its target does; it starts at rest when the target appears.
function follow(follower, now, target) {
    if (!target) return undefined;
    follower ??= new Follower(now);
    follower.advance(now, target);
    return follower;
}
