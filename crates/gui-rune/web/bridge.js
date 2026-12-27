// The Rune shell's message boundary with the page (docs/rune-gui-rust.md, slice 6). The page
// installs `globalThis.alchemiiShell` (crates/cli/web/shell.mjs); every call carries JSON both
// ways, and a thrown error comes back as `{ "error": message }`.
export function call(name, arg) {
    const shell = globalThis.alchemiiShell;
    const f = shell?.[name];
    if (typeof f !== "function") return JSON.stringify({ error: `The page has no ${name}.` });
    try {
        const result = f.call(shell, arg === "" ? undefined : JSON.parse(arg));
        return result === undefined ? undefined : JSON.stringify(result);
    } catch (error) {
        return JSON.stringify({ error: String(error?.message ?? error) });
    }
}

// The shell's sounds (src/sound/web.rs). Browsers allow audio only after a press or a key, so
// the context is made on the first one; before that nothing is queued and nothing complains.
const RATE = 48000;
const sound = { context: undefined, music: undefined, playing: new Set(), buffers: new Map(), end: 0, timer: 0 };

function wakeSound() {
    try {
        if (!sound.context) {
            const context = new AudioContext({ sampleRate: RATE, latencyHint: "interactive" });
            sound.music = context.createGain();
            sound.music.connect(context.destination);
            sound.context = context;
        }
        if (sound.context.state === "suspended" && !document.hidden) sound.context.resume().catch(() => {});
    } catch { /* no audio here: the shell stays silent */ }
}
if (typeof window !== "undefined") {
    for (const type of ["pointerup", "keydown", "touchend"]) {
        addEventListener(type, () => { if (navigator.userActivation?.isActive ?? true) wakeSound(); }, { capture: true, passive: true });
    }
    // A hidden page goes quiet, and carries on where it was.
    document.addEventListener("visibilitychange", () => {
        if (document.hidden) sound.context?.suspend().catch(() => {});
        else if (sound.context) sound.context.resume().catch(() => {});
    });
}
const sounding = () => sound.context?.state === "running";

export function soundTimer(tick) {
    clearInterval(sound.timer);
    sound.timer = tick ? setInterval(tick, 100) : 0;
}
export function soundAhead() {
    return sounding() ? Math.max(0, sound.end - sound.context.currentTime) : -1;
}
function buffer(frames) {
    const length = frames.length / 2;
    const made = sound.context.createBuffer(2, length, RATE);
    const left = made.getChannelData(0), right = made.getChannelData(1);
    for (let i = 0; i < length; i++) {
        left[i] = frames[2 * i];
        right[i] = frames[2 * i + 1];
    }
    return made;
}
export function soundLoad(id, frames) {
    if (!sounding()) return false;
    sound.buffers.set(id, buffer(frames));
    return true;
}
export function soundPlay(id, wait, level, ducks) {
    const made = sound.buffers.get(id);
    if (!sounding() || !made) return;
    const { context, music, playing } = sound;
    const source = context.createBufferSource(), gain = context.createGain();
    source.buffer = made;
    gain.gain.value = level;
    source.connect(gain).connect(context.destination);
    const entry = { source, gain };
    playing.add(entry);
    source.onended = () => { playing.delete(entry); gain.disconnect(); };
    source.start(context.currentTime + wait);
    if (ducks) {
        const at = context.currentTime + wait;
        music.gain.cancelScheduledValues(at);
        music.gain.setTargetAtTime(0.55, at, 0.08);
        music.gain.setTargetAtTime(1, at + 0.6, 0.12);
    }
}
export function soundHush() {
    if (!sound.context) return;
    const now = sound.context.currentTime;
    for (const { source, gain } of sound.playing) {
        gain.gain.setTargetAtTime(0, now, 0.004);
        source.stop(now + 0.03);
    }
}
export function soundMusic(frames) {
    if (!sounding()) return;
    const { context, music } = sound;
    const source = context.createBufferSource();
    source.buffer = buffer(frames);
    source.connect(music);
    source.onended = () => source.disconnect();
    // After a gap (a stalled page) start a little ahead again.
    const at = sound.end > context.currentTime ? sound.end : context.currentTime + 0.03;
    source.start(at);
    sound.end = at + source.buffer.duration;
}
