// Phone controller page (spec 06b). Served by `rewiind serve --phone` to phones on the local
// network; turns touches and the phone's motion sensors into Wii Remote, Nunchuk or GameCube
// controller state and streams it to the game page over a direct WebRTC data channel.
import {
    GAMECUBE, GAMECUBE_BUTTONS, MOTION, NUNCHUK, NUNCHUK_BUTTONS, PING, PONG, POINTER, REMOTE, RUMBLE,
    encodeState, mailbox, neutralState, rooms, rtcConfiguration, toBase64,
} from "./phone-link.mjs";
import { DEGREES, Motion, askForMotion, clamp, fromPage, length, toPage, toWorld } from "./phone-motion.mjs";
import { fillScreen, setUpFullScreen, stayAwake } from "./phone-screen.mjs";
import { dpadDirections, keepStill, placeStick, restStick } from "./phone-touch.mjs";

const $ = id => document.getElementById(id);
const [roomId, joinSecret] = location.hash.slice(1).split(".");
// Under the game on the same screen (home.mjs), where the page around both passes everything on.
const isHere = window.parent !== window && new URLSearchParams(location.search).has("here");
const toHere = message => window.parent.postMessage({ rewiind: true, type: "pad", ...message }, location.origin);
const SAVED = "rewiind-phone-peer:" + roomId;
// Degrees of turn across the whole picture, roughly a Wii Remote's view of its sensor bar.
const WIDTH_DEGREES = 34, HEIGHT_DEGREES = 26;
const HEARTBEAT_MS = 16;
const pointerLayouts = new Set(["remote", "nunchuk"]);

let layout = "remote", consoleKind, chosen = false;
let player, title = "";
let peer, link, joining, pc, inputChannel, controlChannel, via = "offline", rtt;
let seq = 0, lastSent = 0, lastRelay = 0, shakeStart = 0, rejoinTimer;
const packet = new Uint8Array(40);

// Touch state.
const touches = new Map();
const held = { remote: new Set(), nunchuk: new Set(), gamecube: new Set() };
const sticks = { nunchuk: [0, 0], main: [0, 0], c: [0, 0] };
const triggers = [0, 0];
let shaking = false;

const motion = new Motion();
const aim = {
    motion: true, yaw0: undefined, pitch0: undefined, rotation: undefined, current: undefined,
    offset: [0, 0], lastTap: 0, dragged: false,
};

// ---- Motion ----

// Acceleration in g in the Wii Remote's frame (x left, y toward the player, z up out of the
// buttons), spec 03c. The phone's top edge is the remote's pointing end, except sideways, where
// the left edge of the screen is (D-pad on the left, 1 and 2 on the right).
function remoteAcceleration() {
    const hardware = motion.hardwareUp();
    let result = [0, 0, 1];
    if (hardware) {
        const [x, y, z] = toPage(hardware, motion.screenAngle());
        result = layout === "sideways" ? [-y, x, z] : [-x, -y, z];
    }
    if (shaking) {
        const time = (performance.now() - shakeStart) / 1000;
        result[0] += 3 * Math.sin(2 * Math.PI * 6 * time);
    }
    return result;
}

// Pointing from the orientation angles: the heading and elevation of the remote's pointing end,
// relative to where it pointed when last centred. Touch drags on the aim pad add an offset.
function updatePointer(event) {
    if (event.alpha === null || event.beta === null || event.gamma === null) return;
    const front = fromPage(layout === "sideways" ? [-1, 0, 0] : [0, 1, 0], motion.screenAngle());
    const world = toWorld(front, event.alpha, event.beta, event.gamma);
    const yaw = Math.atan2(world[1], world[0]) / DEGREES;
    const pitch = Math.asin(clamp(world[2] / (length(world) || 1), -1, 1)) / DEGREES;
    if (aim.yaw0 === undefined) [aim.yaw0, aim.pitch0] = [yaw, pitch];
    const turn = ((yaw - aim.yaw0 + 540) % 360) - 180;
    aim.rotation = [turn, pitch - aim.pitch0];
    aim.current = [yaw, pitch];
}

function pointer() {
    const [turn, lift] = aim.motion && aim.rotation ? aim.rotation : [0, 0];
    return [
        clamp(0.5 - turn / WIDTH_DEGREES + aim.offset[0], -0.5, 1.5),
        clamp(0.5 - lift / HEIGHT_DEGREES + aim.offset[1], -0.5, 1.5),
    ];
}

function centerPointer() {
    aim.offset = [0, 0];
    if (!aim.current) return;
    [aim.yaw0, aim.pitch0] = aim.current;
    aim.rotation = [0, 0];
}

// ---- Controller state ----

function controllerState() {
    const state = neutralState();
    for (const name of held.remote) state.remote |= REMOTE[name];
    for (const name of held.nunchuk) state.nunchukButtons |= NUNCHUK_BUTTONS[name];
    for (const name of held.gamecube) state.gamecube |= GAMECUBE_BUTTONS[name];
    const axis = value => Math.round(128 + 127 * clamp(value, -1, 1));
    if (layout === "gamecube") {
        state.flags |= GAMECUBE;
        state.stick = [axis(sticks.main[0]), axis(sticks.main[1])];
        state.cStick = [axis(sticks.c[0]), axis(sticks.c[1])];
        state.triggers = triggers.map(value => Math.round(255 * value));
        return state;
    }
    // Without a sensor or a finger to point with, the computer's mouse goes on pointing.
    if (pointerLayouts.has(layout) && (aim.motion && aim.rotation || aim.dragged)) {
        state.flags |= POINTER;
        state.pointer = pointer();
    }
    if (motion.available || shaking) {
        state.flags |= MOTION;
        state.acceleration = remoteAcceleration();
    }
    if (layout === "nunchuk") {
        state.flags |= NUNCHUK;
        state.nunchuk = [axis(sticks.nunchuk[0]), axis(sticks.nunchuk[1])];
    }
    return state;
}

function send() {
    const now = performance.now();
    seq = (seq + 1) & 0xffff;
    encodeState(controllerState(), seq, packet);
    if (isHere) {
        toHere({ bytes: packet.slice() });
        lastSent = now;
        drawAim();
        return;
    }
    if (inputChannel?.readyState === "open") {
        // A backed-up channel would only deliver old input late; skip until it drains.
        if (inputChannel.bufferedAmount < 512) inputChannel.send(packet);
        lastSent = now;
    } else if (via === "relay" && link && now - lastRelay >= 33) {
        lastRelay = lastSent = now;
        link.send({ t: "s", b: toBase64(packet) }).catch(() => {});
    }
    drawAim();
}

// Sending steadily keeps the phone's Wi-Fi radio awake, which avoids power-save delays, and
// repairs any lost packet within one interval.
setInterval(() => {
    if (via !== "offline" && performance.now() - lastSent >= HEARTBEAT_MS) send();
}, HEARTBEAT_MS / 2);

// ---- Touch ----

const keySelector = "[data-r],[data-n],[data-g],[data-dpad]";
const anySelector = keySelector + ",[data-action],[data-stick],[data-aim]";

function hit(x, y, selector) {
    return document.elementFromPoint(x, y)?.closest(selector);
}

// Up, down, left and right as seen on the sideways remote's own D-pad (its pointing end is to
// the left of the screen), so the guest gets the buttons the player physically presses.
const sidewaysDirections = { up: "right", down: "left", left: "up", right: "down" };

function refresh() {
    const before = JSON.stringify([...held.remote, "|", ...held.nunchuk, "|", ...held.gamecube]);
    for (const set of Object.values(held)) set.clear();
    triggers.fill(0);
    shaking = false;
    for (const element of document.querySelectorAll(".down")) element.classList.remove("down");
    for (const touch of touches.values()) {
        if (touch.kind === "action" && touch.element.dataset.action === "shake") {
            shaking = true;
            touch.element.classList.add("down");
        }
        if (touch.kind !== "key" || !touch.element) continue;
        const { element } = touch;
        if (element.dataset.dpad) {
            const target = element.dataset.dpad === "gamecube" ? held.gamecube : held.remote;
            for (const visible of dpadDirections(element, touch.x, touch.y)) {
                element.querySelector(`[data-dir="${visible}"]`)?.classList.add("down");
                target.add(element.dataset.dpad === "sideways" ? sidewaysDirections[visible] : visible);
            }
            continue;
        }
        element.classList.add("down");
        if (element.dataset.r) held.remote.add(element.dataset.r);
        if (element.dataset.n) held.nunchuk.add(element.dataset.n);
        if (element.dataset.g) held.gamecube.add(element.dataset.g);
        if (element.dataset.trigger) triggers[Number(element.dataset.trigger)] = 1;
    }
    const after = JSON.stringify([...held.remote, "|", ...held.nunchuk, "|", ...held.gamecube]);
    if (after.length > before.length) navigator.vibrate?.(8);
    send();
}

function moveStick(touch) {
    sticks[touch.element.dataset.stick] = placeStick(touch);
}

function releaseStick(element) {
    sticks[element.dataset.stick] = [0, 0];
    restStick(element);
}

document.addEventListener("pointerdown", event => {
    if (event.target.closest("header, #menu, #cover")) return;
    const element = hit(event.clientX, event.clientY, anySelector);
    if (!element) return;
    event.preventDefault();
    const touch = { element, x: event.clientX, y: event.clientY };
    if (element.dataset.stick) {
        Object.assign(touch, { kind: "stick", origin: [event.clientX, event.clientY] });
        element.classList.add("active");
        moveStick(touch);
    } else if (element.hasAttribute("data-aim")) {
        Object.assign(touch, { kind: "aim" });
        const now = performance.now();
        if (now - aim.lastTap < 320) centerPointer();
        aim.lastTap = now;
    } else if (element.dataset.action) {
        Object.assign(touch, { kind: "action" });
        const action = element.dataset.action;
        if (action === "shake") shakeStart = performance.now();
        if (action === "center") centerPointer();
        if (action === "aim") {
            aim.motion = !aim.motion;
            if (aim.motion) centerPointer();
            showAim();
        }
    } else {
        touch.kind = "key";
    }
    touches.set(event.pointerId, touch);
    refresh();
}, { passive: false });

document.addEventListener("pointermove", event => {
    const touch = touches.get(event.pointerId);
    if (!touch) return;
    event.preventDefault();
    const [lastX, lastY] = [touch.x, touch.y];
    touch.x = event.clientX;
    touch.y = event.clientY;
    if (touch.kind === "stick") {
        moveStick(touch);
        send();
    } else if (touch.kind === "aim") {
        const rect = touch.element.getBoundingClientRect();
        aim.dragged = true;
        aim.offset[0] += 1.5 * (touch.x - lastX) / rect.width;
        aim.offset[1] += 1.5 * (touch.y - lastY) / rect.height;
        send();
    } else if (touch.kind === "key") {
        // Fingers slide between buttons, as on a real pad.
        const element = hit(touch.x, touch.y, keySelector);
        if (element !== touch.element || element?.dataset.dpad) {
            touch.element = element;
            refresh();
        }
    }
}, { passive: false });

function lift(event) {
    const touch = touches.get(event.pointerId);
    if (!touch) return;
    touches.delete(event.pointerId);
    if (touch.kind === "stick") releaseStick(touch.element);
    refresh();
}
document.addEventListener("pointerup", lift);
document.addEventListener("pointercancel", lift);
keepStill("header, #menu, #cover, #tip", "#menu");
motion.listen(send, updatePointer);

// ---- Connection ----

function deviceName() {
    const agent = navigator.userAgent;
    if (/iPhone/.test(agent)) return "iPhone";
    if (/iPad/.test(agent)) return "iPad";
    if (/Android/.test(agent)) return "Android phone";
    return "Phone";
}

async function join() {
    let saved;
    try { saved = JSON.parse(sessionStorage.getItem(SAVED) ?? "null"); } catch { /* new phone */ }
    if (rooms) {
        // One at a time: a second one with the same name would push the first out.
        joining ??= rooms().then(({ joinRoom }) => {
            link?.close();
            return joinRoom({
                room: roomId, join: joinSecret, saved, name: deviceName(),
                alive: () => inputChannel?.readyState === "open",
                joined(answer) {
                    peer = answer;
                    try { sessionStorage.setItem(SAVED, JSON.stringify(answer)); } catch { /* optional */ }
                },
            });
        }).finally(() => { joining = undefined; });
        link = await joining;
        if (via === "offline") via = "connecting";
        status();
        return;
    }
    const response = await fetch("/__phone/join", {
        method: "POST", cache: "no-store",
        headers: { "ReWiind-Phone": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ room: roomId, join: joinSecret, peer: saved?.peer, token: saved?.token, name: deviceName() }),
    });
    const body = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(body.error || `Could not join (${response.status}).`);
    try { sessionStorage.setItem(SAVED, JSON.stringify(body)); } catch { /* optional */ }
    peer = body;
    link = mailbox("/__phone/", { "ReWiind-Room": roomId, "ReWiind-Peer": body.peer, "ReWiind-Token": body.token });
    if (via === "offline") via = "connecting";
    status();
}

async function receive() {
    for (;;) {
        let messages;
        try {
            messages = await link.receive();
        } catch (error) {
            if (error.status === 410 || error.status === 404) {
                try { sessionStorage.removeItem(SAVED); } catch { /* optional */ }
                try {
                    await join();
                } catch (failure) {
                    via = "offline";
                    status(failure.message);
                    await new Promise(resolve => setTimeout(resolve, 3000));
                }
            } else {
                await new Promise(resolve => setTimeout(resolve, 1000));
            }
            continue;
        }
        for (const { data } of messages) {
            try { await handle(data); } catch { /* the host offers again */ }
        }
    }
}

async function handle(data) {
    if (data?.t === "offer") await answer(data);
    else if (data?.t === "ice" && data.candidate) await pc?.addIceCandidate(data.candidate).catch(() => {});
}

async function answer(offer) {
    pc?.close();
    inputChannel = controlChannel = undefined;
    const connection = new RTCPeerConnection(rtcConfiguration(Array.isArray(offer.iceServers) ? offer.iceServers : []));
    pc = connection;
    via = "connecting";
    status();
    connection.ondatachannel = ({ channel }) => {
        if (channel.label === "input") {
            channel.binaryType = "arraybuffer";
            inputChannel = channel;
            const opened = () => {
                via = "direct";
                clearTimeout(rejoinTimer);
                status();
                send();
            };
            channel.onopen = opened;
            if (channel.readyState === "open") opened();
            channel.onmessage = message;
            channel.onclose = () => { if (inputChannel === channel) lost(); };
        } else if (channel.label === "control") {
            controlChannel = channel;
            channel.onmessage = control;
        }
    };
    connection.onicecandidate = ({ candidate }) => {
        if (candidate) link.send({ t: "ice", candidate: candidate.toJSON() }).catch(() => {});
    };
    connection.onconnectionstatechange = () => {
        if (pc === connection && connection.connectionState === "failed") lost();
    };
    await connection.setRemoteDescription({ type: "offer", sdp: offer.sdp });
    await connection.setLocalDescription(await connection.createAnswer());
    await link.send({ t: "answer", sdp: connection.localDescription.sdp });
    // No direct path (some networks isolate devices): send input through the computer instead.
    setTimeout(() => {
        if (pc === connection && inputChannel?.readyState !== "open") {
            via = "relay";
            status();
        }
    }, 5000);
}

function lost() {
    inputChannel = undefined;
    via = "relay";
    status();
    // Ask the game page to offer again; it does so when it is back (after a reload, say).
    clearTimeout(rejoinTimer);
    rejoinTimer = setTimeout(() => join().catch(() => {}), 2000);
}

function message(event) {
    const bytes = new Uint8Array(event.data);
    if (bytes[0] === PONG && bytes.length >= 12) {
        rtt = performance.now() - new DataView(bytes.buffer).getFloat64(4, true);
        status();
    } else if (bytes[0] === RUMBLE) {
        rumble(bytes[1] === 1);
    }
}

let rumbleTimer;
function rumble(on) {
    clearInterval(rumbleTimer);
    if (!navigator.vibrate) return;
    if (!on) {
        navigator.vibrate(0);
        return;
    }
    navigator.vibrate(200);
    rumbleTimer = setInterval(() => navigator.vibrate(200), 180);
}

function control(event) {
    let data;
    try { data = JSON.parse(event.data); } catch { return; }
    if (data.t !== "info") return;
    player = data.player;
    title = data.title ?? "";
    if (data.console !== consoleKind) {
        consoleKind = data.console;
        let saved;
        try { saved = localStorage.getItem("rewiind-phone-layout:" + consoleKind); } catch { /* optional */ }
        if (saved) setLayout(saved, false);
        else if (!chosen) setLayout(consoleKind === "gamecube" ? "gamecube" : "remote", false);
    }
    status();
}

// Round trips over the input channel, for the latency shown on both screens.
setInterval(() => {
    if (inputChannel?.readyState !== "open") return;
    const ping = new Uint8Array(12);
    ping[0] = PING;
    new DataView(ping.buffer).setFloat64(4, performance.now(), true);
    inputChannel.send(ping);
    if (rtt !== undefined && controlChannel?.readyState === "open") {
        controlChannel.send(JSON.stringify({ t: "rtt", ms: rtt }));
    }
}, 1000);

// ---- Screen ----

function status(text) {
    $("dot").dataset.state = via;
    $("player").textContent = player ? `Player ${player}` : "";
    const how = { direct: "Connected", relay: rooms ? "Connected through the internet" : "Connected through the computer", connecting: "Connecting…", offline: "Not connected" }[via];
    const parts = [text ?? how];
    if (via === "direct" && rtt !== undefined) parts.push(`${Math.round(rtt)} ms`);
    if (title && via !== "offline") parts.push(title);
    $("link").textContent = parts.join(" · ");
    for (const button of document.querySelectorAll("#menu [data-slot]")) {
        button.setAttribute("aria-pressed", String(Number(button.dataset.slot) + 1 === player));
    }
}

function setLayout(name, remember = true) {
    if (!["remote", "sideways", "nunchuk", "gamecube"].includes(name)) return;
    layout = name;
    document.body.dataset.layout = name;
    if (remember) {
        chosen = true;
        try { localStorage.setItem("rewiind-phone-layout:" + (consoleKind ?? "any"), name); } catch { /* optional */ }
    }
    for (const button of document.querySelectorAll("#menu [data-layout]")) {
        button.setAttribute("aria-pressed", String(button.dataset.layout === name));
    }
    motion.forgetAngle();
    centerPointer();
    send();
}

addEventListener("resize", () => {
    motion.forgetAngle();
});

function showAim() {
    const text = !window.isSecureContext ? "Drag here to aim (motion needs HTTPS)"
        : !motion.available ? "Drag here to aim"
            : aim.motion ? "Point at the screen · double-tap to centre"
                : "Drag here to aim";
    for (const help of document.querySelectorAll(".aim-help")) help.textContent = text;
    for (const button of document.querySelectorAll('[data-action="aim"]')) {
        button.textContent = aim.motion ? "Motion aim: on" : "Motion aim: off";
    }
}

function drawAim() {
    const [x, y] = pointer();
    for (const cursor of document.querySelectorAll(".aim .cursor")) {
        cursor.style.left = clamp(x, 0, 1) * 100 + "%";
        cursor.style.top = clamp(y, 0, 1) * 100 + "%";
        cursor.style.opacity = x >= 0 && x <= 1 && y >= 0 && y <= 1 ? "1" : ".3";
    }
    if (layout === "sideways") {
        const [ax] = remoteAcceleration();
        $("tilt-bar").style.transform = `rotate(${clamp(ax, -1, 1) * -60}deg)`;
    }
}

$("open-menu").onclick = () => { $("menu").hidden = !$("menu").hidden; };
$("close-menu").onclick = () => { $("menu").hidden = true; };
for (const button of document.querySelectorAll("#menu [data-layout]")) {
    button.onclick = () => setLayout(button.dataset.layout);
}
for (const button of document.querySelectorAll("#menu [data-slot]")) {
    button.onclick = () => {
        const message = { t: "slot", slot: Number(button.dataset.slot) };
        if (isHere) toHere({ message });
        else if (controlChannel?.readyState === "open") controlChannel.send(JSON.stringify(message));
        else link?.send(message).catch(() => {});
    };
}

setUpFullScreen($("full"), $("tip"));

document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
        // Release everything when the phone locks or switches apps.
        for (const touch of touches.values()) if (touch.kind === "stick") releaseStick(touch.element);
        touches.clear();
        refresh();
    } else {
        stayAwake();
        if (via !== "direct" && peer) join().catch(() => {});
    }
});

let started = false;
async function connect() {
    if (!roomId || !joinSecret || started) return;
    $("go").disabled = true;
    $("cover-text").textContent = "Connecting…";
    try {
        await join();
    } catch (error) {
        const message = error?.message || String(error);
        $("cover-text").textContent = `Could not connect: ${message}`;
        globalThis.rewiindReport?.(`join failed: ${message}`);
        $("go").disabled = false;
        return;
    }
    started = true;
    $("cover").hidden = true;
    stayAwake();
    showAim();
    receive();
}

$("go").onclick = () => {
    askForMotion();
    // Only a tap may ask for it.
    fillScreen();
    connect();
};

// A new connection as the same player, for when this one is stuck.
$("again").onclick = async () => {
    if (!started) return;
    $("again").disabled = true;
    clearTimeout(rejoinTimer);
    const old = pc;
    pc = inputChannel = controlChannel = rtt = undefined;
    old?.close();
    via = "connecting";
    status("Connecting again…");
    try {
        await join();
    } catch (error) {
        via = "offline";
        status(error?.message || String(error));
    }
    $("again").disabled = false;
};

setLayout(layout, false);
showAim();
status();
// Opened without a room: only the QR code's link carries one.
if (isHere) {
    document.body.dataset.here = "";
    $("cover").hidden = true;
    via = "direct";
    addEventListener("message", event => {
        if (event.origin !== location.origin || event.source !== window.parent || event.data?.type !== "to-pad") return;
        if (event.data.text) control({ data: event.data.text });
        else if (event.data.bytes?.[0] === RUMBLE) rumble(event.data.bytes[1] === 1);
    });
    // The game's page may start later than this one.
    const hello = setInterval(() => { if (consoleKind) clearInterval(hello); else toHere({ message: { t: "hello" } }); }, 500);
    addEventListener("click", askForMotion, { once: true });
    addEventListener("pointerup", askForMotion, { once: true });
    showAim();
    status();
} else if (!roomId || !joinSecret) {
    $("cover-text").textContent = "Scan the QR code on the game screen with this phone's camera.";
    $("go").hidden = true;
}
// Paired before in this tab, so a reload goes straight on. Motion and the screen wait for the next tap.
let paired;
try { paired = !isHere && sessionStorage.getItem(SAVED); } catch { /* it asks again */ }
if (paired) {
    connect();
    addEventListener("click", askForMotion, { once: true });
    addEventListener("pointerup", askForMotion, { once: true });
}
// The code of another room, opened in the same tab.
addEventListener("hashchange", () => location.reload());
globalThis.rewiindRemoteReady = true;
