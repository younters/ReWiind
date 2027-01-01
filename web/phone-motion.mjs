// A phone's motion sensors for the pages that make it a controller (spec 06b): remote.mjs and gamepad.mjs.
// Vectors are in the phone's hardware frame (x right, y toward the top, z out of the screen) or in the page's,
// which turns with the screen (x right, y up, z toward the user).

export const DEGREES = Math.PI / 180;
export const dot = (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
export const length = a => Math.hypot(a[0], a[1], a[2]);
export const clamp = (value, low, high) => Math.min(high, Math.max(low, value));
const cross = (a, b) => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];

// Gravity's reaction ("up", what an accelerometer at rest reads) from the orientation angles.
function upFromOrientation(beta, gamma) {
    const b = beta * DEGREES, g = gamma * DEGREES;
    return [-Math.sin(g) * Math.cos(b), Math.sin(b), Math.cos(b) * Math.cos(g)];
}

// Rotation of a device-frame vector into the world frame (x east, y north, z up) for the
// orientation angles: R = Rz(alpha) Rx(beta) Ry(gamma).
export function toWorld([x, y, z], alpha, beta, gamma) {
    const [ca, sa] = [Math.cos(alpha * DEGREES), Math.sin(alpha * DEGREES)];
    const [cb, sb] = [Math.cos(beta * DEGREES), Math.sin(beta * DEGREES)];
    const [cg, sg] = [Math.cos(gamma * DEGREES), Math.sin(gamma * DEGREES)];
    [x, z] = [cg * x + sg * z, -sg * x + cg * z];
    [y, z] = [cb * y - sb * z, sb * y + cb * z];
    [x, y] = [ca * x - sa * y, sa * x + ca * y];
    return [x, y, z];
}

// Hardware vector into the page's frame.
export function toPage([x, y, z], angle) {
    switch (angle) {
        case 90: return [-y, x, z];
        case 270: return [y, -x, z];
        case 180: return [-x, -y, z];
        default: return [x, y, z];
    }
}

export function fromPage([x, y, z], angle) {
    return toPage([x, y, z], (360 - angle) % 360);
}

// Browsers disagree on which of the turning rate's three names means which axis: alpha, beta and gamma
// are x, y and z in some, and z, x and y in others.
const AXES = [[0, 1, 2], [1, 2, 0]];
const named = (rates, [x, y, z]) => [rates[x], rates[y], rates[z]];

export class Motion {
    raw; sign = 0; up; samples = 0; available = false;
    #rates; #axes = AXES[0]; #errors = [0, 0]; #seen = 0; #before; #landscape;

    // `moved` is called for each reading of the accelerometer, `turned` with each event of the orientation.
    listen(moved, turned) {
        addEventListener("deviceorientation", event => {
            if (event.beta === null || event.gamma === null) return;
            this.up = upFromOrientation(event.beta, event.gamma);
            this.available = true;
            this.#learnAxes(event.timeStamp);
            turned?.(event);
        });
        addEventListener("devicemotion", event => {
            const a = event.accelerationIncludingGravity;
            if (!a || a.x === null || a.y === null || a.z === null) return;
            const raw = [a.x, a.y, a.z].map(value => value / 9.80665);
            // Platforms disagree on the sign of this reading. Learn it once from the orientation
            // angles while the phone is steady.
            if (!this.sign && this.up && Math.abs(length(raw) - 1) < 0.12) {
                const agreement = dot(raw, this.up);
                if (Math.abs(agreement) > 0.85) this.sign = Math.sign(agreement);
            }
            // Without orientation events, use the platform's usual sign: iOS reports the opposite
            // of the specification's.
            if (!this.sign && !this.up && ++this.samples > 30) {
                this.sign = /iPhone|iPad|iPod/.test(navigator.userAgent) ? -1 : 1;
            }
            this.raw = raw;
            const r = event.rotationRate;
            this.#rates = r && r.alpha !== null && r.beta !== null && r.gamma !== null ? [r.alpha, r.beta, r.gamma] : undefined;
            this.available = true;
            moved?.();
        });
    }

    // While the phone turns, "up" moves through its frame just as the rates say, if their axes are right.
    #learnAxes(time) {
        const before = this.#before;
        this.#before = { up: this.up, time };
        if (!before || !this.#rates || length(this.#rates) < 30) return;
        const seconds = (time - before.time) / 1000;
        if (!(seconds > 0.004 && seconds < 0.1)) return;
        const change = this.up.map((value, i) => (value - before.up[i]) / seconds);
        AXES.forEach((axes, i) => {
            const foretold = cross(this.up, named(this.#rates, axes).map(value => value * DEGREES));
            this.#errors[i] = 0.95 * this.#errors[i] + Math.hypot(...change.map((value, j) => value - foretold[j]));
        });
        if (++this.#seen < 10) return;
        const [first, second] = this.#errors;
        if (first < 0.5 * second) this.#axes = AXES[0];
        if (second < 0.5 * first) this.#axes = AXES[1];
    }

    // What an accelerometer reads, in g: about 1 upward at rest.
    hardwareUp() {
        if (this.raw && this.sign) return this.raw.map(value => value * this.sign);
        return this.up;
    }

    // Degrees a second by the right hand about the hardware's axes, if the phone tells.
    hardwareRates() {
        return this.#rates && named(this.#rates, this.#axes);
    }

    // The page's rotation relative to the hardware: 0 in portrait; in landscape 90 when the phone
    // is turned counterclockwise (its top to the left) and 270 when turned clockwise. Gravity says
    // which way up the phone is whenever it is clear; the browser's value covers the rest.
    screenAngle() {
        if (innerWidth <= innerHeight) return 0;
        const up = this.hardwareUp();
        if (up && Math.abs(up[0]) > 0.5) this.#landscape = up[0] > 0 ? 90 : 270;
        if (this.#landscape) return this.#landscape;
        const legacy = typeof window.orientation === "number" ? window.orientation : screen.orientation?.angle ?? 90;
        return ((legacy % 360) + 360) % 360 === 270 ? 270 : 90;
    }

    forgetAngle() {
        this.#landscape = undefined;
    }
}

// iOS gives motion only after a tap asked for it, and only in a secure context. Nobody waits for
// the answer: motion events start arriving whenever access is granted.
export function askForMotion() {
    for (const kind of [globalThis.DeviceMotionEvent, globalThis.DeviceOrientationEvent]) {
        try {
            if (typeof kind?.requestPermission === "function") kind.requestPermission().catch(() => {});
        } catch { /* motion stays off */ }
    }
}
