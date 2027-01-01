// The whole screen, and a screen that stays on, for the pages that make a phone a controller.

const page = document.documentElement;
const enter = page.requestFullscreen ?? page.webkitRequestFullscreen;
const isFull = () => !!(document.fullscreenElement ?? document.webkitFullscreenElement);
const isApp = navigator.standalone || matchMedia("(display-mode: standalone), (display-mode: fullscreen)").matches;
const canFill = !!enter && (document.fullscreenEnabled ?? document.webkitFullscreenEnabled ?? false);

// For a tap. Nothing happens where a page cannot, or need not.
export async function fillScreen() {
    if (!canFill || isApp) return;
    try { await enter.call(page, { navigationUI: "hide" }); } catch { /* the page stays as it is */ }
}

// `button` goes to the full screen and back. Where a page cannot do that, `tip` says what can.
export function setUpFullScreen(button, tip) {
    button.hidden = !!isApp;
    button.onclick = () => {
        if (!canFill) tip.hidden = false;
        else if (isFull()) (document.exitFullscreen ?? document.webkitExitFullscreen).call(document);
        else fillScreen();
    };
    tip.querySelector("button").onclick = () => { tip.hidden = true; };
    for (const type of ["fullscreenchange", "webkitfullscreenchange"]) {
        document.addEventListener(type, () => {
            button.setAttribute("aria-pressed", String(isFull()));
            button.setAttribute("aria-label", isFull() ? "Leave full screen" : "Full screen");
        });
    }
}

let wakeLock;
export async function stayAwake() {
    try { wakeLock = await navigator.wakeLock?.request("screen"); } catch { /* optional */ }
}
