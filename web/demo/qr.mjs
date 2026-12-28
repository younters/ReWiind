// QR codes for the pairing link: bytes at error correction level M, versions 1 to 10, as in blood/pkg/server/qr.blood.
const CORRECTION = [10, 16, 26, 18, 24, 16, 18, 22, 22, 26];
// Data bytes of each block.
const BLOCKS = [
    [16], [28], [44], [32, 32], [43, 43], [27, 27, 27, 27], [31, 31, 31, 31], [38, 38, 39, 39], [36, 36, 36, 37, 37], [43, 43, 43, 43, 44],
];
const MARKS = [[], [6, 18], [6, 22], [6, 26], [6, 30], [6, 34], [6, 22, 38], [6, 24, 42], [6, 26, 46], [6, 28, 50]];
const MASKS = [
    (x, y) => (x + y) % 2, (x, y) => y % 2, x => x % 3, (x, y) => (x + y) % 3, (x, y) => ((y >> 1) + Math.floor(x / 3)) % 2,
    (x, y) => (x * y) % 2 + (x * y) % 3, (x, y) => ((x * y) % 2 + (x * y) % 3) % 2, (x, y) => ((x + y) % 2 + (x * y) % 3) % 2,
];

const power = new Uint8Array(510), log = new Uint8Array(256);
for (let i = 0, value = 1; i < 255; i++) {
    power[i] = power[i + 255] = value;
    log[value] = i;
    value = value << 1 ^ (value & 0x80 ? 0x11d : 0);
}
const times = (a, b) => a && b ? power[log[a] + log[b]] : 0;

function correction(data, count) {
    let generator = [1];
    for (let i = 0; i < count; i++) {
        const next = [...generator, 0];
        generator.forEach((value, at) => { next[at + 1] ^= times(value, power[i]); });
        generator = next;
    }
    const rest = [...data, ...new Array(count).fill(0)];
    for (let i = 0; i < data.length; i++) {
        const lead = rest[i];
        generator.forEach((value, at) => { rest[i + at] ^= times(value, lead); });
    }
    return rest.slice(data.length);
}

function codewords(bytes, version) {
    const blocks = BLOCKS[version - 1], room = blocks.reduce((a, b) => a + b);
    const bits = [];
    const push = (value, count) => { for (let i = count - 1; i >= 0; i--) bits.push(value >> i & 1); };
    push(4, 4);
    push(bytes.length, version < 10 ? 8 : 16);
    for (const byte of bytes) push(byte, 8);
    push(0, Math.min(4, 8 * room - bits.length));
    while (bits.length % 8) bits.push(0);
    const data = [];
    for (let i = 0; i < bits.length; i += 8) data.push(parseInt(bits.slice(i, i + 8).join(""), 2));
    for (let i = 0; data.length < room; i++) data.push(i % 2 ? 0x11 : 0xec);
    let at = 0;
    const parts = blocks.map(size => data.slice(at, at += size));
    const checks = parts.map(part => correction(part, CORRECTION[version - 1]));
    const mixed = lists => Array.from({ length: Math.max(...lists.map(own => own.length)) }, (_, i) =>
        lists.filter(own => i < own.length).map(own => own[i])).flat();
    return [...mixed(parts), ...mixed(checks)];
}

function remainder(value, divisor, bits) {
    const top = 31 - Math.clz32(divisor);
    let rest = value << top;
    for (let i = bits + top - 1; i >= top; i--) if (rest >> i & 1) rest ^= divisor << (i - top);
    return value << top | rest;
}

function penalty(cells, size) {
    let total = 0, dark = 0;
    const at = (x, y) => cells[y * size + x];
    for (const get of [at, (x, y) => at(y, x)]) {
        for (let y = 0; y < size; y++) {
            let line = "", run = 0;
            for (let x = 0; x < size; x++) {
                run = x && get(x, y) === get(x - 1, y) ? run + 1 : 1;
                if (run === 5) total += 3; else if (run > 5) total++;
                line += get(x, y);
            }
            for (let x = 0; x + 11 <= size; x++) {
                const part = line.slice(x, x + 11);
                if (part === "10111010000" || part === "00001011101") total += 40;
            }
        }
    }
    for (let y = 0; y < size; y++) {
        for (let x = 0; x < size; x++) {
            dark += at(x, y);
            if (x && y && at(x, y) === at(x - 1, y) && at(x, y) === at(x, y - 1) && at(x, y) === at(x - 1, y - 1)) total += 3;
        }
    }
    return total + 10 * Math.floor(Math.abs(20 * dark / (size * size) - 10));
}

/** The code of `text` as `{ size, cells }`, 1 for dark. */
export function qrCode(text) {
    const bytes = new TextEncoder().encode(text);
    const version = BLOCKS.findIndex((own, i) => own.reduce((a, b) => a + b) * 8 >= 4 + (i < 9 ? 8 : 16) + 8 * bytes.length) + 1;
    if (!version) throw new Error("This link is too long for a QR code.");
    const size = 17 + 4 * version;
    const cells = new Uint8Array(size * size), fixed = new Uint8Array(size * size);
    const set = (x, y, dark) => {
        if (x < 0 || y < 0 || x >= size || y >= size) return;
        cells[y * size + x] = Number(dark);
        fixed[y * size + x] = 1;
    };
    for (let i = 0; i < size; i++) { set(i, 6, i % 2 === 0); set(6, i, i % 2 === 0); }
    for (const [cx, cy] of [[3, 3], [size - 4, 3], [3, size - 4]]) {
        for (let y = -4; y <= 4; y++) {
            for (let x = -4; x <= 4; x++) {
                const ring = Math.max(Math.abs(x), Math.abs(y));
                set(cx + x, cy + y, ring !== 2 && ring !== 4);
            }
        }
    }
    const marks = MARKS[version - 1], last = marks.at(-1);
    for (const cy of marks) {
        for (const cx of marks) {
            if ((cx === 6 && cy === 6) || (cx === 6 && cy === last) || (cx === last && cy === 6)) continue;
            for (let y = -2; y <= 2; y++) for (let x = -2; x <= 2; x++) set(cx + x, cy + y, Math.max(Math.abs(x), Math.abs(y)) !== 1);
        }
    }
    const format = mask => {
        // Level M is 0.
        const bits = remainder(mask, 0x537, 5) ^ 0x5412, bit = i => bits >> i & 1;
        for (let i = 0; i < 6; i++) { set(8, i, bit(i)); set(14 - i - 9, 8, bit(i + 9)); }
        set(8, 7, bit(6)); set(8, 8, bit(7)); set(7, 8, bit(8));
        for (let i = 0; i < 8; i++) set(size - 1 - i, 8, bit(i));
        for (let i = 8; i < 15; i++) set(8, size - 15 + i, bit(i));
        set(8, size - 8, 1);
    };
    format(0);
    if (version > 6) {
        const bits = remainder(version, 0x1f25, 6);
        for (let i = 0; i < 18; i++) {
            const a = size - 11 + i % 3, b = Math.floor(i / 3);
            set(a, b, bits >> i & 1);
            set(b, a, bits >> i & 1);
        }
    }
    const words = codewords(bytes, version);
    let at = 0;
    for (let right = size - 1; right > 0; right -= 2) {
        if (right === 6) right = 5;
        const up = (right + 1 & 2) === 0;
        for (let step = 0; step < size; step++) {
            const y = up ? size - 1 - step : step;
            for (const x of [right, right - 1]) {
                if (fixed[y * size + x]) continue;
                cells[y * size + x] = at < 8 * words.length ? words[at >> 3] >> (7 - (at & 7)) & 1 : 0;
                at++;
            }
        }
    }
    const plain = cells.slice();
    let best, least = Infinity;
    for (let mask = 0; mask < 8; mask++) {
        cells.set(plain);
        for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) if (!fixed[y * size + x] && MASKS[mask](x, y) === 0) cells[y * size + x] ^= 1;
        format(mask);
        const own = penalty(cells, size);
        if (own < least) { least = own; best = cells.slice(); }
    }
    return { size, cells: best };
}

/** The code as SVG text. */
export function qrPicture(text) {
    const { size, cells } = qrCode(text);
    const across = size + 8, unit = Math.ceil(240 / across), whole = across * unit;
    let path = "";
    for (let y = 0; y < size; y++) {
        for (let x = 0; x < size; x++) if (cells[y * size + x]) path += `M${(x + 4) * unit} ${(y + 4) * unit}h${unit}v${unit}h-${unit}z`;
    }
    return `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><svg xmlns="http://www.w3.org/2000/svg" version="1.1" width="${whole}" height="${whole}" `
        + `viewBox="0 0 ${whole} ${whole}" shape-rendering="crispEdges"><path d="M0 0h${whole}v${whole}H0z" fill="#fff"/><path fill="#000" d="${path}"/></svg>`;
}
