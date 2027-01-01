// Pictures that a program sends one after the other in a single long answer (blood/pkg/server/pad.blood). Each has a
// head of 16 bytes: its length, its number, its width and height, and zeros. A head of zeros is a sign of life.
// Plain HTTPS, as Safari on iPhone refuses WebSockets to a certificate that was accepted for a page only.

const HEAD = 16;
// The program gives a sign of life twice a second.
const SILENCE_MS = 4000;

export class PictureStream {
    // The newest picture that came, and how many were drawn.
    number = 0; drawn = 0;
    #draw; #arrived; #newest; #busy = false; #stops;

    // `draw` gets each bitmap, and `arrived` is called for each picture, drawn or not.
    constructor({ draw, arrived }) {
        this.#draw = draw;
        this.#arrived = arrived;
    }

    // Reads until the answer ends. Returns its status.
    async read(url, headers) {
        this.#stops?.abort();
        const stops = this.#stops = new AbortController();
        let timer;
        const alive = () => {
            clearTimeout(timer);
            timer = setTimeout(() => stops.abort(), SILENCE_MS);
        };
        alive();
        try {
            const response = await fetch(url, { headers, cache: "no-store", signal: stops.signal });
            if (!response.ok) return response.status;
            const reader = response.body.getReader();
            let held = new Uint8Array(1 << 17), length = 0;
            for (;;) {
                const { done, value } = await reader.read();
                if (done) return response.status;
                alive();
                if (length + value.length > held.length) {
                    const larger = new Uint8Array(2 * (length + value.length));
                    larger.set(held.subarray(0, length));
                    held = larger;
                }
                held.set(value, length);
                length += value.length;
                let at = 0;
                while (length - at >= HEAD) {
                    const head = new DataView(held.buffer, at, HEAD);
                    const size = head.getUint32(0, true);
                    if (length - at < HEAD + size) break;
                    if (size) this.#take(head.getUint32(4, true), held.slice(at + HEAD, at + HEAD + size));
                    at += HEAD + size;
                }
                held.copyWithin(0, at, length);
                length -= at;
            }
        } finally {
            clearTimeout(timer);
        }
    }

    stop() {
        this.#stops?.abort();
    }

    #take(number, bytes) {
        this.number = number;
        this.#newest = bytes;
        this.#arrived();
        this.#show();
    }

    // Only the newest is drawn, however long that takes.
    async #show() {
        if (this.#busy) return;
        this.#busy = true;
        while (this.#newest) {
            const blob = new Blob([this.#newest], { type: "image/jpeg" });
            this.#newest = undefined;
            try {
                const bitmap = await createImageBitmap(blob);
                this.#draw(bitmap);
                bitmap.close();
                this.drawn++;
            } catch { /* the next one */ }
        }
        this.#busy = false;
    }
}
