// What fingers do on the pages that make a phone a controller: remote.mjs and gamepad.mjs.

const STICK_RADIUS = 44;

// The directions of a D-pad under a finger at x, y: none in its middle, two near a corner.
export function dpadDirections(element, x, y) {
    const rect = element.getBoundingClientRect();
    const dx = (x - rect.left) / rect.width - 0.5, dy = (y - rect.top) / rect.height - 0.5;
    const result = [];
    if (Math.hypot(dx, dy) < 0.1) return result;
    const angle = Math.atan2(-dy, dx) * 180 / Math.PI;
    if (angle > -67.5 && angle < 67.5) result.push("right");
    if (angle > 22.5 && angle < 157.5) result.push("up");
    if (angle > 112.5 || angle < -112.5) result.push("left");
    if (angle < -22.5 && angle > -157.5) result.push("down");
    return result;
}

// A stick is where the finger came down. Draws it, and returns its right and up from -1 to 1.
export function placeStick({ element, origin, x, y }) {
    const rect = element.getBoundingClientRect();
    let dx = x - origin[0], dy = y - origin[1];
    const distance = Math.hypot(dx, dy);
    if (distance > STICK_RADIUS) [dx, dy] = [dx * STICK_RADIUS / distance, dy * STICK_RADIUS / distance];
    const base = element.querySelector(".base"), knob = element.querySelector(".knob");
    base.style.left = origin[0] - rect.left + "px";
    base.style.top = origin[1] - rect.top + "px";
    knob.style.left = origin[0] + dx - rect.left + "px";
    knob.style.top = origin[1] + dy - rect.top + "px";
    return [dx / STICK_RADIUS, -dy / STICK_RADIUS];
}

export function restStick(element) {
    element.classList.remove("active");
    const knob = element.querySelector(".knob");
    knob.style.left = knob.style.top = "";
}

// Nothing zooms, scrolls or selects: Safari does not keep to the viewport's own `user-scalable=no`.
// `controls` are the page's own buttons, and `scrolls` may scroll.
export function keepStill(controls, scrolls) {
    const isControl = event => event.target.closest?.(controls);
    document.addEventListener("contextmenu", event => event.preventDefault());
    for (const type of ["gesturestart", "gesturechange", "gestureend", "dblclick"]) {
        document.addEventListener(type, event => event.preventDefault(), { passive: false });
    }
    document.addEventListener("touchstart", event => {
        if (event.touches.length > 1 || !isControl(event)) event.preventDefault();
    }, { passive: false });
    document.addEventListener("touchmove", event => {
        if (event.touches.length > 1 || !(scrolls && event.target.closest?.(scrolls))) event.preventDefault();
    }, { passive: false });
    let lastTouchEnd = 0;
    document.addEventListener("touchend", event => {
        // The second tap of a double tap, on a button of the page too, which is pressed here instead.
        const again = event.timeStamp - lastTouchEnd < 350;
        lastTouchEnd = event.timeStamp;
        if (!isControl(event)) event.preventDefault();
        else if (again && event.cancelable) {
            event.preventDefault();
            event.target.closest("button")?.click();
        }
    }, { passive: false });
    // If it is zoomed all the same, such as by the browser's own menu, the same viewport set anew leads back.
    visualViewport?.addEventListener("resize", () => {
        if (visualViewport.scale < 1.02) return;
        const view = document.querySelector('meta[name="viewport"]'), { content } = view;
        view.content = "width=device-width";
        requestAnimationFrame(() => { view.content = content; });
    });
}
