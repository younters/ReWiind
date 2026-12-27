// How long the server may take: one try, all tries of a read, and the pause between two tries.
const PATIENCE = { tryMs: 20_000, totalMs: 120_000, pauseMs: 1_000 };

// No complete answer: a slow drive, a lost connection or a stopped server. Worth another try,
// unlike an answer that refuses the read or does not fit it.
class NoAnswer extends Error {}

async function noAnswer(step) {
    try {
        return await step;
    } catch (error) {
        throw new NoAnswer(String(error?.message ?? error));
    }
}

// The range protocol is shared by the title page's probe and the disc reader worker.
async function range(url, first, last, probing = false, tryMs = PATIENCE.tryMs) {
    const response = await noAnswer(fetch(url, {
        mode: "same-origin", redirect: "error", cache: "no-store",
        signal: AbortSignal.timeout(tryMs),
        headers: { "Alchemii-Disc": "1", Range: `bytes=${first}-${last}` },
    }));
    if (response.status !== 206) {
        await response.body?.cancel();
        if (probing && (response.status === 404 || response.status === 200)) return;
        throw new Error(`Disc range returned HTTP ${response.status}.`);
    }

    const header = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(response.headers.get("content-range") ?? "");
    const total = Number(header?.[3]);
    const count = last - first + 1;
    if (!header || Number(header[1]) !== first || Number(header[2]) !== last
        || !Number.isSafeInteger(total) || total <= last
        || response.headers.get("content-length") !== String(count) || !response.body) {
        await response.body?.cancel();
        throw new Error("Invalid disc range response.");
    }

    const reader = response.body.getReader();
    const bytes = new Uint8Array(count);
    let length = 0;
    for (;;) {
        const { done, value } = await noAnswer(reader.read());
        if (done) break;
        if (length + value.length > count) {
            await reader.cancel();
            throw new Error("Disc range exceeded its declared length.");
        }
        bytes.set(value, length);
        length += value.length;
    }
    if (length !== count) throw new NoAnswer("Incomplete disc range.");
    return { total, bytes };
}

export async function probeDisc(key) {
    if (!/^[0-9a-f]{64}$/i.test(key)) return;
    const url = new URL(`/__alchemii/disc/${key}`, location.href).href;
    const result = await range(url, 0, 0, true);
    if (result) return { url, length: result.total };
}

// Reads a range, and asks again when no complete answer came: a slow drive slows the game down
// but does not stop it. With a `totalMs` of 0 there is one try.
export async function readDisc({ url, length }, first, last, patience = {}) {
    const { tryMs, totalMs, pauseMs } = { ...PATIENCE, ...patience };
    const began = performance.now();
    for (let tries = 1; ; tries++) {
        try {
            const { total, bytes } = await range(url, first, last, false, tryMs);
            if (total !== length) throw new Error("The served disc length changed.");
            return bytes;
        } catch (error) {
            if (!(error instanceof NoAnswer)) throw error;
            const waited = performance.now() - began;
            if (waited + pauseMs >= totalMs) {
                throw new Error(`The disc did not answer in ${tries} tries over ${Math.round(waited / 1000)} seconds (${error.message}). `
                    + "Check that its drive is connected and that alchemii serve is running.");
            }
        }
        await new Promise(resolve => setTimeout(resolve, pauseMs));
    }
}
