// The Wii Remote pointer on the Rune menus (home page and a title's HOME): the first Remote
// (by player slot) that points at the screen moves the Rune hand cursor, and its A presses
// what is under it. Rune sees ordinary pointer events on its canvas, so hover and press work
// as with a mouse; the drawn cursor mirrors the image Rune sets on the canvas.
import { REMOTE } from "./gamepads.mjs";

const POINTER_ID = 41;
// A Remote points once it has moved this far (of the picture's size), and rests after this long without
// moving. One that lies on a table, or a phone without motion sensors, leaves the screen to the mouse.
const WAKE = 0.02, STIR = 0.004, REST_MS = 8000;
// Rune's image cursors: `image-set(url("blob:…") 2x) 7 3, auto`.
const CURSOR = /url\("?([^")]+)"?\)\s*([\d.]+)x\)\s*([\d.]+)\s+([\d.]+)/;

export function remoteCursor() {
    const hand = document.createElement("div");
    hand.id = "remote-cursor";
    hand.setAttribute("aria-hidden", "true");
    Object.assign(hand.style, {
        position: "fixed", left: "0", top: "0", zIndex: "2147483647", pointerEvents: "none",
        display: "none", width: "14px", height: "14px", borderRadius: "50%",
        border: "2px solid white", boxShadow: "0 0 3px black", backgroundRepeat: "no-repeat",
        backgroundSize: "contain", boxSizing: "border-box",
    });
    const mount = () => document.body.append(hand);
    if (document.body) mount(); else addEventListener("DOMContentLoaded", mount, { once: true });
    let shown = false, held = undefined, last, image, hot = [7, 7];
    const places = new Map();
    let mouseAt = -Infinity;
    addEventListener("pointermove", event => {
        if (event.isTrusted && (event.movementX || event.movementY)) mouseAt = performance.now();
    }, { capture: true, passive: true });

    function points({ slot, source, pointer }) {
        const key = `${source}${slot}`, now = performance.now();
        if (!pointer || !pointer.every(value => Number.isFinite(value) && value >= 0 && value <= 1)) {
            places.delete(key);
            return false;
        }
        const place = places.get(key);
        if (!place) {
            places.set(key, { at: pointer, moved: -Infinity });
            return false;
        }
        const awake = () => place.moved > mouseAt && now - place.moved < REST_MS;
        if (Math.hypot(pointer[0] - place.at[0], pointer[1] - place.at[1]) > (awake() ? STIR : WAKE)) {
            place.at = pointer;
            place.moved = now;
        }
        return awake();
    }

    const send = (canvas, type, x, y, buttons) => canvas.dispatchEvent(new PointerEvent(type, {
        bubbles: true, cancelable: true, composed: true, clientX: x, clientY: y,
        pointerId: POINTER_ID, pointerType: "mouse", isPrimary: true, button: type === "pointermove" ? -1 : 0, buttons,
    }));

    function draw(canvas, x, y) {
        const match = CURSOR.exec(canvas.style.cursor || "");
        if (match && match[1] !== image) {
            image = match[1];
            const scale = Number(match[2]) || 1;
            const probe = new Image();
            probe.onload = () => {
                if (image !== match[1]) return;
                Object.assign(hand.style, {
                    backgroundImage: `url("${image}")`, border: "none", borderRadius: "0", boxShadow: "none",
                    width: `${probe.naturalWidth / scale}px`, height: `${probe.naturalHeight / scale}px`,
                });
                hot = [Number(match[3]), Number(match[4])];
            };
            probe.src = image;
        }
        hand.style.transform = `translate(${x - hot[0]}px, ${y - hot[1]}px)`;
        if (!shown) hand.style.display = "block";
        shown = true;
    }

    function hide() {
        if (held) send(held.canvas, "pointerup", held.x, held.y, 0);
        held = undefined;
        last = undefined;
        if (shown) hand.style.display = "none";
        shown = false;
    }

    return {
        // `canvas`: the Rune canvas taking input, or null. `remotes`: [{ slot, buttons, pointer }]
        // with `pointer` as [x, y] over the picture (0..1) or null. Returns the remotes with A
        // removed from the one pointing, as its press went to the cursor.
        update(canvas, remotes) {
            const ordered = [...remotes].sort((a, b) => a.slot - b.slot);
            const awake = canvas ? ordered.filter(points) : [];
            const active = awake[0];
            const rect = active && canvas.getBoundingClientRect();
            if (!active || !rect.width || !rect.height) {
                hide();
                return ordered;
            }
            const x = rect.left + active.pointer[0] * rect.width;
            const y = rect.top + active.pointer[1] * rect.height;
            const pressed = !!(active.buttons & REMOTE.a);
            if (!last || Math.abs(last[0] - x) >= 0.5 || Math.abs(last[1] - y) >= 0.5) {
                send(canvas, "pointermove", x, y, held ? 1 : 0);
                last = [x, y];
            }
            if (pressed && !held) {
                send(canvas, "pointerdown", x, y, 1);
                held = { canvas, x, y };
            } else if (!pressed && held) {
                send(canvas, "pointerup", x, y, 0);
                held = undefined;
            }
            draw(canvas, x, y);
            return ordered.map(remote => remote === active ? { ...remote, buttons: remote.buttons & ~REMOTE.a } : remote);
        },
        hide() {
            places.clear();
            hide();
        },
    };
}
