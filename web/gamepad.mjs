// A phone as the console's GamePad: the program that plays the title serves this page over HTTPS
// (blood/pkg/server/pad.blood), sends the pictures of the GamePad's screen as one long answer, and takes
// what the phone holds as small requests.
import { Motion, askForMotion, clamp, toPage } from "./phone-motion.mjs";
import { fillScreen, setUpFullScreen, stayAwake } from "./phone-screen.mjs";
import { dpadDirections, keepStill, placeStick, restStick } from "./phone-touch.mjs";
import { PictureStream } from "./picture-stream.mjs";

const $ = id => document.getElementById(id);
const secret = location.hash.slice(1);
const JOINED = "rewiind-gamepad:" + secret.slice(0, 8);
// The bits of the GamePad's buttons. A double tap on a stick presses it.
const BUTTONS = {
    home: 1 << 1, minus: 1 << 2, plus: 1 << 3, r: 1 << 4, l: 1 << 5, zr: 1 << 6, zl: 1 << 7,
    down: 1 << 8, up: 1 << 9, right: 1 << 10, left: 1 << 11, y: 1 << 12, x: 1 << 13, b: 1 << 14, a: 1 << 15,
};
const STICK_PRESSES = [1 << 18, 1 << 17];
const RECORD_BYTES = 56, KIND = 1, TOUCHES = 1, TOUCHED = 2, MOVES = 4;
// The program lets go of everything after a second of silence.
const HEARTBEAT_MS = 50;
// A record that is late for so long may be overtaken by another.
const LATE_MS = 120;

let token, title = "", started = false;
let state = "off", delay, rate = 0;

// ---- What is held ----

const fingers = new Map();
const sticks = [[0, 0], [0, 0]];
const lastTaps = [0, 0];
// `pressed` and `tapped` are what happened since the last record.
let buttons = 0, pressed = 0, touch, tapped = false;
const motion = new Motion();
let moves = true;

function place(finger) {
    const rect = $("picture").getBoundingClientRect();
    const at = (value, start, size) => Math.round(clamp((value - start) / size, 0, 1) * 4095);
    return [at(finger.x, rect.left, rect.width), 4095 - at(finger.y, rect.top, rect.height)];
}

function refresh() {
    let now = 0;
    for (const element of document.querySelectorAll(".down")) element.classList.remove("down");
    for (const finger of fingers.values()) {
        const { element, kind } = finger;
        if (kind === "stick" && finger.presses) {
            now |= STICK_PRESSES[element.dataset.stick];
            element.classList.add("down");
        }
        if (kind !== "key" || !element) continue;
        if (element.dataset.key) {
            now |= BUTTONS[element.dataset.key];
            element.classList.add("down");
        } else {
            for (const name of dpadDirections(element, finger.x, finger.y)) {
                now |= BUTTONS[name];
                element.querySelector(`[data-dir="${name}"]`).classList.add("down");
            }
        }
    }
    if (now & ~buttons) navigator.vibrate?.(8);
    pressed |= now & ~buttons;
    buttons = now;
    send();
}

const KEYS = "[data-key],[data-dpad]";
const hit = (event, selector) => document.elementFromPoint(event.clientX, event.clientY)?.closest(selector);

document.addEventListener("pointerdown", event => {
    const element = hit(event, KEYS + ",[data-stick],#picture");
    if (!element || event.target.closest("button,#cover,#tip")) return;
    event.preventDefault();
    const finger = { element, kind: "key", x: event.clientX, y: event.clientY };
    if (element.dataset.stick) {
        const now = performance.now(), i = element.dataset.stick;
        Object.assign(finger, { kind: "stick", origin: [finger.x, finger.y], presses: now - lastTaps[i] < 300 });
        lastTaps[i] = now;
        element.classList.add("active");
        sticks[i] = placeStick(finger);
    } else if (element.id === "picture") {
        // The screen knows one finger at a time.
        if ([...fingers.values()].some(own => own.kind === "touch")) return;
        finger.kind = "touch";
        touch = place(finger);
        tapped = true;
    }
    fingers.set(event.pointerId, finger);
    refresh();
}, { passive: false });

document.addEventListener("pointermove", event => {
    const finger = fingers.get(event.pointerId);
    if (!finger) return;
    event.preventDefault();
    finger.x = event.clientX;
    finger.y = event.clientY;
    if (finger.kind === "stick") sticks[finger.element.dataset.stick] = placeStick(finger);
    else if (finger.kind === "touch") touch = place(finger);
    else {
        // Fingers slide between buttons, as on a real pad.
        const element = hit(event, KEYS);
        if (element === finger.element && !element?.hasAttribute("data-dpad")) return;
        finger.element = element;
        return refresh();
    }
    send();
}, { passive: false });

function drop(finger) {
    if (finger.kind === "stick") {
        sticks[finger.element.dataset.stick] = [0, 0];
        restStick(finger.element);
    }
}

function lift(event) {
    const finger = fingers.get(event.pointerId);
    if (!finger) return;
    fingers.delete(event.pointerId);
    drop(finger);
    refresh();
}
document.addEventListener("pointerup", lift);
document.addEventListener("pointercancel", lift);
keepStill("button, #cover, #tip");
motion.listen(() => send());
addEventListener("resize", () => motion.forgetAngle());

// ---- What is sent ----

let number = 0, posts = [], waits = false, lastSent = 0;
const stream = new PictureStream({
    draw(bitmap) {
        const canvas = $("picture");
        if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) [canvas.width, canvas.height] = [bitmap.width, bitmap.height];
        canvas.getContext("2d", { alpha: false, desynchronized: true }).drawImage(bitmap, 0, 0);
    },
    // The next picture leaves once the program knows that this one is here.
    arrived: () => send(),
});

function record() {
    const view = new DataView(new ArrayBuffer(RECORD_BYTES));
    const up = moves ? motion.hardwareUp() : undefined;
    const down = [...fingers.values()].some(finger => finger.kind === "touch");
    view.setUint8(0, KIND);
    view.setUint8(1, (down ? TOUCHES : 0) | (tapped ? TOUCHED : 0) | (up ? MOVES : 0));
    view.setUint32(4, number = (number + 1) >>> 0, true);
    view.setUint32(8, buttons, true);
    view.setUint32(12, pressed, true);
    sticks.flat().forEach((value, i) => view.setInt16(16 + 2 * i, Math.round(32767 * value), true));
    (touch ?? [0, 0]).forEach((value, i) => view.setUint16(24 + 2 * i, value, true));
    if (up) {
        // The console counts to the right, out of the screen and toward the player, and how gravity pulls.
        const angle = motion.screenAngle();
        const [x, y, z] = toPage(up, angle);
        const [turnX, turnY, turnZ] = toPage(motion.hardwareRates() ?? [0, 0, 0], angle).map(value => value / 360);
        [-x, -z, y, turnX, turnZ, -turnY].forEach((value, i) => view.setFloat32(28 + 4 * i, clamp(value, -20, 20), true));
    }
    view.setUint32(52, stream.number, true);
    return view.buffer;
}

const headers = () => ({ "ReWiind-Phone": "1", "ReWiind-Token": token });

// The newest state goes once the record before it is there, so that none ever waits behind another.
function send() {
    if (!started) return;
    const now = performance.now();
    if (posts.length > 1 || posts.length && now - posts[0].at < LATE_MS) {
        waits = true;
        return;
    }
    waits = false;
    lastSent = now;
    const post = { at: now, token };
    posts.push(post);
    const body = record(), owed = [pressed, tapped];
    pressed = 0;
    tapped = false;
    fetch("/__pad/held", { method: "POST", cache: "no-store", headers: headers(), body, keepalive: document.hidden }).then(response => {
        if (post.token !== token) return;
        if (response.status === 410) stop("Another phone is the GamePad now.");
        else if (response.ok) {
            const took = performance.now() - now;
            delay = delay === undefined ? took : delay + 0.1 * (took - delay);
            reached(true);
        }
    }, () => {
        // What was pressed has not been seen yet.
        pressed |= owed[0];
        tapped ||= owed[1];
        reached(false);
        return new Promise(resolve => setTimeout(resolve, 250));
    }).finally(() => {
        posts = posts.filter(own => own !== post);
        if (waits) send();
    });
}
setInterval(() => { if (waits || performance.now() - lastSent >= HEARTBEAT_MS) send(); }, HEARTBEAT_MS / 2);

// ---- The connection ----

function show(text) {
    $("dot").dataset.state = state;
    const parts = [text ?? { on: "Connected", wait: "Looking for the title…", off: "Not connected" }[state]];
    if (state === "on" && delay !== undefined) parts.push(`${Math.round(delay)} ms`, `${rate} ${rate === 1 ? "picture" : "pictures"}/s`);
    if (title) parts.push(title);
    $("status").textContent = parts.join(" · ");
}

function reached(is) {
    const now = is ? "on" : "wait";
    if (now === state) return;
    state = now;
    show();
}
let counted = 0;
setInterval(() => {
    rate = stream.drawn - counted;
    counted = stream.drawn;
    if (started) show();
}, 1000);

async function join() {
    const response = await fetch("/__pad/join", {
        method: "POST", cache: "no-store", headers: { "ReWiind-Phone": "1", "Content-Type": "application/json" }, body: JSON.stringify({ secret }),
    });
    const answer = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(answer.error || `The program said no (${response.status}).`);
    ({ token, title } = answer);
}

// Reads pictures for as long as this phone is the GamePad, and begins again after each break.
async function watch() {
    const own = token;
    while (started && token === own) {
        try {
            const status = await stream.read("/__pad/pictures", headers());
            if (status === 410) return stop("Another phone is the GamePad now.");
        } catch { /* the network went away, or the phone slept */ }
        await new Promise(resolve => setTimeout(resolve, 500));
    }
}

function stop(text) {
    if (!started) return;
    started = false;
    state = "off";
    stream.stop();
    try { sessionStorage.removeItem(JOINED); } catch { /* optional */ }
    $("cover").hidden = false;
    $("cover-text").textContent = text;
    $("go").textContent = "Use this phone";
    $("go").disabled = false;
    show();
}

async function connect() {
    if (!secret || started) return;
    $("go").disabled = true;
    $("cover-text").textContent = "Connecting…";
    try {
        await join();
    } catch (error) {
        $("cover-text").textContent = `Could not connect: ${error?.message || error}`;
        $("go").disabled = false;
        return;
    }
    started = true;
    try { sessionStorage.setItem(JOINED, "1"); } catch { /* optional */ }
    $("cover").hidden = true;
    reached(true);
    stayAwake();
    watch();
    send();
}

$("go").onclick = () => {
    // Only a tap may ask for these.
    askForMotion();
    fillScreen();
    connect();
};

document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
        // Let go of everything when the phone locks or switches apps.
        for (const finger of fingers.values()) drop(finger);
        fingers.clear();
        refresh();
        stream.stop();
    } else stayAwake();
});

// ---- The page ----

function choose(button, on) { button.setAttribute("aria-pressed", String(on)); }
$("motion").onclick = () => { moves = !moves; choose($("motion"), moves); send(); };
$("alone").onclick = () => {
    const alone = document.body.dataset.view !== "picture";
    document.body.dataset.view = alone ? "picture" : "pad";
    choose($("alone"), alone);
};
setUpFullScreen($("full"), $("tip"));
show();

let again;
try { again = sessionStorage.getItem(JOINED); } catch { /* it asks again */ }
if (!secret) {
    $("cover-text").textContent = "Scan the code on the GamePad's screen of the title with this phone's camera.";
    $("go").hidden = true;
} else if (again) {
    // Joined before in this tab, so a reload goes straight on. Motion waits for the next tap.
    connect();
    addEventListener("pointerup", askForMotion, { once: true });
}
// The code of another title, opened in the same tab.
addEventListener("hashchange", () => location.reload());
globalThis.rewiindRemoteReady = true;
