// Single-producer, single-consumer packet rings in shared memory (spec 09 section 4). The page
// relays WebHID input reports to the machine worker through one ring, and the worker's output
// reports come back through another. A packet is one kind byte, a little-endian device number
// and its payload; it is stored after a two-byte length.
export const HID_REPORT = 0;
export const HID_CONNECTED = 1;
export const HID_DISCONNECTED = 2;
const HEAD = 0, TAIL = 1;
const HEADER_BYTES = 8;
export const HID_RING_BYTES = 64 * 1024;

export function allocateHidRing(bytes = HID_RING_BYTES) {
    return new SharedArrayBuffer(HEADER_BYTES + bytes);
}

export function hidRing(buffer) {
    const index = new Int32Array(buffer, 0, 2);
    const bytes = new Uint8Array(buffer, HEADER_BYTES);
    const size = bytes.length;
    const put = (position, byte) => { bytes[position % size] = byte; };
    return {
        // Appends a packet; false if the ring is full.
        write(kind, device, payload = new Uint8Array()) {
            const length = 5 + payload.length;
            const head = Atomics.load(index, HEAD);
            const tail = Atomics.load(index, TAIL);
            if (length > 0xffff || size - (head - tail) < length + 2) return false;
            put(head, length & 255);
            put(head + 1, length >> 8);
            put(head + 2, kind);
            for (let i = 0; i < 4; i++) put(head + 3 + i, (device >>> (8 * i)) & 255);
            for (let i = 0; i < payload.length; i++) put(head + 7 + i, payload[i]);
            Atomics.store(index, HEAD, head + length + 2);
            return true;
        },
        // Removes the next packet into `output`; returns its length, or -1 if none. A packet
        // longer than `output` is dropped and reported with its full length.
        read(output) {
            const tail = Atomics.load(index, TAIL);
            if (tail === Atomics.load(index, HEAD)) return -1;
            const length = bytes[tail % size] | (bytes[(tail + 1) % size] << 8);
            for (let i = 0; i < Math.min(length, output.length); i++) output[i] = bytes[(tail + 2 + i) % size];
            Atomics.store(index, TAIL, tail + length + 2);
            return length;
        },
    };
}

export function hidPacket(kind, device, payload) {
    return { kind, device, payload };
}

export function parsePacket(bytes) {
    const device = bytes[1] | (bytes[2] << 8) | (bytes[3] << 16) | (bytes[4] << 24);
    return { kind: bytes[0], device: device >>> 0, payload: bytes.subarray(5) };
}
