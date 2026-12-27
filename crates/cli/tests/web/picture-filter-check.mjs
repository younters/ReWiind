// Spec 04c item 9 fixture checks, used for software frames and the Chrome shader.
import { filterPlan, fitPicture } from "../../web/picture-filter.mjs";

const filters = ["nearest", "bilinear", "sharp-bilinear", "spatial"];
const sizes = [[32, 24], [48, 36], [64, 48], [80, 60], [96, 72], [128, 96], [24, 18], [43, 19]];
const assert = (condition, message) => { if (!condition) throw new Error(message); };

export function fixture(width, height, sample) {
    const rgb = new Uint8Array(width * height * 3);
    for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) rgb.set(sample(x, y), (y * width + x) * 3);
    }
    return rgb;
}

const rgbGray = value => [value, value, value];

function weights(index, source, target, mode) {
    const centre = (index + 0.5) * source / target;
    const bound = x => Math.max(0, Math.min(source - 1, x));
    if (mode === "nearest") return [[Math.floor(centre), 1]];
    if (mode === "bilinear") {
        const left = Math.floor(centre - 0.5), weight = centre - 0.5 - left;
        return [[bound(left), 1 - weight], [bound(left + 1), weight]];
    }
    const lo = index * source / target, hi = (index + 1) * source / target;
    const result = [];
    for (let at = Math.floor(lo); at < Math.ceil(hi); at++) {
        result.push([at, (Math.min(hi, at + 1) - Math.max(lo, at)) * target / source]);
    }
    return result;
}

function expectedFit(ow, oh, matching) {
    if (matching) return [0, 0, ow, oh];
    const w = Math.round(oh * 4 / 3);
    return [Math.floor((ow - w) / 2), 0, w, oh];
}

export async function checkFilters(draw) {
    let checked = 0;
    const whole = fitPicture(2190, 1718, 912, false, true);
    assert([whole.x, whole.y, whole.w, whole.h].join() === "487,403,1216,912", "whole picture size");
    const sourceImages = [
        fixture(32, 24, (x, y) => rgbGray(((x ^ y) & 1) * 255)),
        fixture(32, 24, (x, y) => x % 5 === 2 || y % 5 === 2 ? [224, 112, 36] : [32, 75, 120]),
        fixture(32, 24, x => rgbGray(Math.floor(x * 255 / 31))),
        fixture(32, 24, x => rgbGray(x < 13 ? 32 : 224)),
    ];
    for (let image = 0; image < sourceImages.length; image++) {
        const src = sourceImages[image];
        for (const [ow, oh] of sizes) {
            const matching = ow * 3 === oh * 4;
            for (const mode of filters) {
                if (mode === "spatial" && ow > 32 && oh > 24) continue;
                const [left, top, width, height] = expectedFit(ow, oh, matching);
                const out = await draw(src, 32, 24, ow, oh, mode, 1);
                const reference = mode === "spatial" ? "bilinear" : mode;
                for (let y = 0; y < oh; y++) {
                    for (let x = 0; x < ow; x++) {
                        const at = (y * ow + x) * 4;
                        assert(out[at + 3] === 255, "output alpha");
                        const inside = x >= left && x < left + width && y >= top && y < top + height;
                        const cols = inside ? weights(x - left, 32, width, reference) : [];
                        const rows = inside ? weights(y - top, 24, height, reference) : [];
                        for (let c = 0; c < 3; c++) {
                            let value = 0;
                            for (const [sy, wy] of rows) {
                                for (const [sx, wx] of cols) value += src[(sy * 32 + sx) * 3 + c] * wx * wy;
                            }
                            const exact = !inside || mode === "nearest" ||
                                mode === "sharp-bilinear" && width % 32 === 0 && height % 24 === 0;
                            assert(Math.abs(out[at + c] - Math.round(value)) <= (exact ? 0 : 1),
                                `${mode} picture ${image} at ${ow}×${oh} pixel ${x},${y}: ${out[at + c]} vs ${value}`);
                        }
                    }
                }
                checked++;
            }
        }
    }
    // An aspect-corrected picture that lands on 2× horizontally and 2.5× vertically.
    const corrected = fixture(40, 24, (x, y) => rgbGray((x + y) % 2 * 255));
    for (const mode of filters.slice(0, 3)) {
        const out = await draw(corrected, 40, 24, 80, 60, mode, 0);
        for (let y = 0; y < 60; y++) {
            for (let x = 0; x < 80; x++) {
                let value = 0;
                for (const [sy, wy] of weights(y, 24, 60, mode)) {
                    for (const [sx, wx] of weights(x, 40, 80, mode)) value += corrected[(sy * 40 + sx) * 3] * wx * wy;
                }
                assert(Math.abs(out[(y * 80 + x) * 4] - Math.round(value)) <= (mode === "nearest" ? 0 : 1),
                    `${mode} unequal ratios at ${x},${y}`);
            }
        }
        checked++;
    }
    for (const scale of [2, 2.5, 3, 4]) {
        const w = 32 * scale, h = 24 * scale;
        for (const slope of [1 / 2, 2 / 3]) {
            const expected = (x, y, intercept) => {
                const edge = (at, bottom) => Math.max(0, slope * at + intercept - bottom) ** 2;
                const lo = x / scale, hi = (x + 1) / scale;
                const bottom = y / scale, top = (y + 1) / scale;
                const area = ((edge(hi, bottom) - edge(lo, bottom)) - (edge(hi, top) - edge(lo, top))) / (2 * slope);
                return 32 + 192 * Math.min(1, Math.max(0, area * scale ** 2));
            };
            const errors = [0, 0, 0];
            let nearestError = 0;
            for (const intercept of [1.15, 1.40, 1.65, 1.90]) {
                const source = fixture(32, 24, (x, y) => rgbGray(y + 0.5 <= slope * (x + 0.5) + intercept ? 224 : 32));
                for (const [level, sharpness] of [0, 0.5, 1].entries()) {
                    const out = await draw(source, 32, 24, w, h, "spatial", sharpness);
                    let first = 0;
                    for (let y = 0; y < h; y++) {
                        let seenBright = false, boundary = w;
                        for (let x = 0; x < w; x++) {
                            const value = out[(y * w + x) * 4];
                            assert(value >= 30 && value <= 226, "Spatial edge overshoot");
                            if (value >= 128 && !seenBright) {
                                seenBright = true;
                                boundary = x;
                            }
                            assert(!seenBright || value >= 128, "Spatial threshold reversal");
                            const distance = ((y + 0.5) / scale - slope * (x + 0.5) / scale - intercept) / Math.hypot(1, slope);
                            if (Math.abs(distance) < 2) {
                                const ref = expected(x, y, intercept);
                                const sample = source[(Math.floor((y + 0.5) / scale) * 32 + Math.floor((x + 0.5) / scale)) * 3];
                                errors[level] += Math.abs(value - ref);
                                if (level === 0) nearestError += Math.abs(sample - ref);
                            }
                            if (Math.abs(distance) > 4) assert(value === (distance < 0 ? 224 : 32), "Spatial flat patch");
                        }
                        assert(boundary >= first, "Spatial bright region must be four-connected");
                        first = boundary;
                    }
                    checked++;
                }
            }
            assert(errors.every(error => error < nearestError), `Spatial ${scale}× slope ${slope}: ${errors} vs ${nearestError}`);
        }
        const grid = fixture(32, 24, (x, y) => rgbGray(x % 5 === 2 || y % 5 === 2 ? 224 : 32));
        for (const strength of [0, 0.5, 1]) {
            const gradient = await draw(sourceImages[2], 32, 24, w, h, "spatial", strength);
            for (let y = 0; y < h; y++) {
                for (let x = 1; x < w; x++) {
                    const index = (y * w + x) * 4;
                    assert(gradient[index] + 1 >= gradient[index - 4], "Spatial gradient reversal");
                }
            }
            const lines = await draw(grid, 32, 24, w, h, "spatial", strength);
            const pixel = (x, y) => lines[(Math.floor((y + 0.5) * scale) * w + Math.floor((x + 0.5) * scale)) * 4];
            for (const line of [2, 7, 12, 17, 22]) {
                assert(pixel(line, 4) >= pixel(line + 1, 4) + 48, "Spatial vertical line");
                assert(pixel(4, line) >= pixel(4, line + 1) + 48, "Spatial horizontal line");
            }
            for (const horizontal of [true, false]) {
                const step = fixture(32, 24, (x, y) => rgbGray((horizontal ? y : x) < 13 ? 32 : 224));
                const edge = await draw(step, 32, 24, w, h, "spatial", strength);
                const stride = horizontal ? w * 4 : 4;
                const n = horizontal ? h : w;
                for (let i = 1; i < n; i++) {
                    assert(edge[i * stride] + 2 >= edge[(i - 1) * stride], "Spatial step reversal");
                }
            }
            checked += 4;
        }
        const soft = fixture(32, 24, x => rgbGray(32 + 48 * Math.max(0, Math.min(4, x - 13))));
        const width = out => {
            const cross = v => {
                for (let x = 1; x < w; x++) {
                    const value = out[x * 4], previous = out[(x - 1) * 4];
                    if (value >= v) return x - 1 + (v - previous) / (value - previous);
                }
            };
            return cross(176) - cross(80);
        };
        const smooth = await draw(soft, 32, 24, w, h, "spatial", 0);
        const boosted = await draw(soft, 32, 24, w, h, "spatial", 1);
        assert(width(boosted) < width(smooth), `Spatial sharpness narrows ramp at ${scale}×`);
        checked += 2;
    }
    return checked;
}

export function softwareFixture(rgb, width, height, ow, oh, filter, sharpness) {
    const out = new Uint8ClampedArray(ow * oh * 4);
    new Uint32Array(out.buffer).fill(0xff000000);
    filterPlan(width, height, ow, oh, false, filter).draw(rgb, out, sharpness);
    return out;
}

export const sampleFixture = fixture(96, 72, (x, y) => {
    if (x < 48 && y < 36) return rgbGray(((x ^ y) & 1) * 224);
    if (y < 36) return x % 5 === 0 || y % 5 === 0 ? [243, 210, 88] : [20, 39, 62];
    if (x < 48) return rgbGray(y - 36 > Math.floor(x * 2 / 3) ? 224 : 32);
    return rgbGray(Math.floor((x - 48) * 255 / 47));
});

if (typeof process !== "undefined" && import.meta.url === new URL(process.argv[1], "file:").href) {
    console.log(`Software final-picture fixtures: ${await checkFilters(softwareFixture)} passed`);
}
