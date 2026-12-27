// Final presentation of the software renderer's finished RGB frames.
const nearest = "nearest";
const bilinear = "bilinear";
const sharp = "sharp-bilinear";
const spatial = "spatial";
const clamp = (value, lo, hi) => Math.min(hi, Math.max(lo, value));
const mix = (a, b, weight) => a + (b - a) * weight;

export function fitPicture(width, height, lines, wide, whole) {
    const [ax, ay] = wide ? [16, 9] : [4, 3];
    let w = clamp(Math.round(height * ax / ay), 1, width);
    let h = clamp(Math.round(width * ay / ax), 1, height);
    if (whole && h >= lines) {
        h -= h % lines;
        w = clamp(Math.round(h * ax / ay), 1, width);
    }
    return { x: Math.floor((width - w) / 2), y: Math.floor((height - h) / 2), w, h };
}

function axis(source, output, filter) {
    const footprint = source / output;
    return Array.from({ length: output }, (_, index) => {
        const centre = (index + 0.5) * source / output;
        if (filter === nearest) return { first: Math.floor(centre), weights: [1] };
        if (filter === sharp && source > output) {
            const lo = index * source / output;
            const hi = (index + 1) * source / output;
            const first = Math.floor(lo);
            const weights = Array.from({ length: Math.ceil(hi) - first }, (_, i) =>
                (Math.min(hi, first + i + 1) - Math.max(lo, first + i)) / footprint);
            return { first, weights };
        }
        const boundary = Math.floor(centre + 0.5);
        const position = filter === sharp
            ? boundary - 1 + clamp((centre - boundary) / footprint + 0.5, 0, 1) : centre - 0.5;
        const at = clamp(position, 0, source - 1);
        const first = Math.floor(at);
        const next = at - first;
        if (!next) return { first, weights: [1] };
        return { first, weights: [1 - next, next] };
    });
}

function separable(rgb, width, height, xAxis, yAxis, image, stride, x, y, horizontal) {
    // Cache each horizontally filtered source scanline. Scaling the vertical axis
    // then reuses the row wherever its sample footprint overlaps another output row.
    const rowSize = xAxis.length * 3;
    for (let row = 0; row < height; row++) {
        let target = row * rowSize;
        for (const { first, weights } of xAxis) {
            const at = (row * width + first) * 3;
            let r = rgb[at] * weights[0], g = rgb[at + 1] * weights[0], b = rgb[at + 2] * weights[0];
            for (let i = 1; i < weights.length; i++) {
                const offset = at + i * 3;
                r += rgb[offset] * weights[i];
                g += rgb[offset + 1] * weights[i];
                b += rgb[offset + 2] * weights[i];
            }
            horizontal[target++] = r;
            horizontal[target++] = g;
            horizontal[target++] = b;
        }
    }
    for (const { first, weights } of yAxis) {
        let source = first * rowSize;
        let target = (y++ * stride + x) * 4;
        for (let col = 0; col < xAxis.length; col++, source += 3, target += 4) {
            let r = horizontal[source] * weights[0], g = horizontal[source + 1] * weights[0], b = horizontal[source + 2] * weights[0];
            for (let i = 1; i < weights.length; i++) {
                const offset = source + i * rowSize;
                r += horizontal[offset] * weights[i];
                g += horizontal[offset + 1] * weights[i];
                b += horizontal[offset + 2] * weights[i];
            }
            image[target] = r;
            image[target + 1] = g;
            image[target + 2] = b;
        }
    }
}

function luma(r, g, b) {
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function filterSpatial(rgb, width, xAxis, yAxis, image, stride, x, y, sharpness, cache) {
    const { light, packed } = cache;
    const height = packed.length / width;
    const rgba = new Uint32Array(image.buffer, image.byteOffset, image.length / 4);
    for (let i = 0; i < light.length; i++) {
        const r = rgb[i * 3], g = rgb[i * 3 + 1], b = rgb[i * 3 + 2];
        light[i] = luma(r, g, b);
        packed[i] = 0xff000000 | b << 16 | g << 8 | r;
    }
    const rx = Math.max(1.75, 2 * width / xAxis.length);
    const ry = Math.max(1.75, 2 * height / yAxis.length);
    const at = (col, row) => ({ col: clamp(col, 0, width - 1), row: clamp(row, 0, height - 1) });

    function sample(col, row, channel) {
        const left = Math.floor(col), top = Math.floor(row);
        const right = Math.min(left + 1, width - 1), bottom = Math.min(top + 1, height - 1);
        return mix(
            mix(rgb[(top * width + left) * 3 + channel], rgb[(top * width + right) * 3 + channel], col - left),
            mix(rgb[(bottom * width + left) * 3 + channel], rgb[(bottom * width + right) * 3 + channel], col - left),
            row - top,
        );
    }

    for (const row of yAxis) {
        const sy = row.weights[1] ?? 0;
        const top = row.first * width, bottom = Math.min(row.first + 1, height - 1) * width;
        let target = (y++ * stride + x) * 4;
        for (const col of xAxis) {
            const sx = col.weights[1] ?? 0;
            const left = col.first, right = Math.min(left + 1, width - 1);
            const a = top + left, b = top + right, c = bottom + left, d = bottom + right;
            if (packed[a] === packed[b] && packed[a] === packed[c] && packed[a] === packed[d]) {
                rgba[target / 4] = packed[a];
                target += 4;
                continue;
            }
            const la = light[a], lb = light[b], lc = light[c], ld = light[d];
            const diagonal = Math.abs(lb - lc) - Math.abs(la - ld);
            const triangle = diagonal > 0 ? Math.min(sx, sy) : Math.max(0, sx + sy - 1);
            const weight = (triangle - sx * sy) * Math.abs(diagonal) / 510;
            const ai = a * 3, bi = b * 3, ci = c * 3, di = d * 3;
            const range = channel => {
                const aa = rgb[ai + channel], bb = rgb[bi + channel], cc = rgb[ci + channel], dd = rgb[di + channel];
                return Math.max(aa, bb, cc, dd) - Math.min(aa, bb, cc, dd);
            };
            const contrast = luma(range(0), range(1), range(2));
            const edgeGain = 1 + clamp((contrast - 96) / 96, 0, 1) * 0.9;
            const gain = contrast ? sharpness * Math.max(0, 1 - contrast * (3 / 255)) : 0;
            let before, after;
            if (gain) {
                const horizontal = Math.abs(lb - la + ld - lc) >= Math.abs(lc - la + ld - lb);
                const px = left + sx, py = row.first + sy;
                before = horizontal ? at(px - rx, py) : at(px, py - ry);
                after = horizontal ? at(px + rx, py) : at(px, py + ry);
            }
            for (let channel = 0; channel < 3; channel++) {
                const aa = rgb[ai + channel], bb = rgb[bi + channel], cc = rgb[ci + channel], dd = rgb[di + channel];
                const reconstructed = mix(mix(aa, bb, sx), mix(cc, dd, sx), sy) + (aa - cc + dd - bb) * weight;
                const low = Math.min(aa, bb, cc, dd), high = Math.max(aa, bb, cc, dd);
                const middle = (low + high) * 0.5;
                const coverage = clamp(middle + (reconstructed - middle) * edgeGain, low, high);
                image[target++] = gain ? clamp(
                    coverage + gain * (coverage - 0.5 *
                        (sample(before.col, before.row, channel) + sample(after.col, after.row, channel))),
                    low, high,
                ) : coverage;
            }
            target++;
        }
    }
}

// A plan is reused across fields and rebuilt on size, aspect or filter changes.
export function filterPlan(width, height, outputWidth, outputHeight, wide, filter, whole = false) {
    const { x, y, w, h } = fitPicture(outputWidth, outputHeight, height, wide, whole);
    if (filter === sharp && w % width === 0 && h % height === 0) filter = nearest;
    if (filter === spatial && (w < width || h < height)) filter = bilinear;
    if (w === width && h === height) filter = nearest;
    const xAxis = axis(width, w, filter), yAxis = axis(height, h, filter);
    const horizontal = filter === nearest || filter === spatial ? undefined : new Float32Array(w * height * 3);
    const spatialCache = filter === spatial ? {
        light: new Float32Array(width * height), packed: new Uint32Array(width * height),
    } : undefined;

    return {
        draw(rgb, rgba, sharpness) {
            if (filter === nearest) {
                let targetRow = y;
                for (const row of yAxis) {
                    let target = (targetRow++ * outputWidth + x) * 4;
                    const offset = row.first * width;
                    for (const col of xAxis) {
                        const source = (offset + col.first) * 3;
                        rgba[target++] = rgb[source];
                        rgba[target++] = rgb[source + 1];
                        rgba[target++] = rgb[source + 2];
                        target++;
                    }
                }
            } else if (filter === spatial) {
                filterSpatial(rgb, width, xAxis, yAxis, rgba, outputWidth, x, y, sharpness, spatialCache);
            } else {
                separable(rgb, width, height, xAxis, yAxis, rgba, outputWidth, x, y, horizontal);
            }
        },
    };
}

export function softwarePresenter(canvas) {
    const context = canvas.getContext("2d", { alpha: false });
    let retained, plan, image, planKey, woven;
    let filter = sharp, sharpness = 0.5, whole = false;

    function draw() {
        if (!retained || !canvas.width || !canvas.height) return;
        const { width, height: fieldHeight, flags, rgb, previous } = retained;
        const wide = Boolean(flags & 4);
        const height = previous ? fieldHeight * 2 : fieldHeight;
        const key = [width, height, canvas.width, canvas.height, wide, filter, whole].join(":");
        if (planKey !== key) {
            planKey = key;
            plan = filterPlan(width, height, canvas.width, canvas.height, wide, filter, whole);
            image = context.createImageData(canvas.width, canvas.height);
            new Uint32Array(image.data.buffer).fill(0xff000000);
        }
        let source = rgb;
        if (previous) {
            const [top, bottom] = flags & 1 ? [previous, rgb] : [rgb, previous];
            if (woven?.length !== rgb.length * 2) woven = new Uint8Array(rgb.length * 2);
            const stride = width * 3;
            for (let row = 0; row < fieldHeight; row++) {
                const start = row * stride;
                woven.set(top.subarray(start, start + stride), 2 * start);
                woven.set(bottom.subarray(start, start + stride), 2 * start + stride);
            }
            source = woven;
        }
        plan.draw(source, image.data, sharpness);
        context.putImageData(image, 0, 0);
    }

    function resize({ width, height }) {
        if (canvas.width === width && canvas.height === height) return;
        canvas.width = width;
        canvas.height = height;
        draw();
    }

    return {
        resize,
        // The picture's size and its place's on the canvas: [width, height, width, height].
        shown() {
            if (!retained || !canvas.width || !canvas.height) return undefined;
            const { width, height: fieldHeight, flags, previous } = retained;
            const height = previous ? fieldHeight * 2 : fieldHeight;
            const { w, h } = fitPicture(canvas.width, canvas.height, height, Boolean(flags & 4), whole);
            return [width, height, w, h];
        },
        field(field) {
            retained = field;
            const wide = String(Boolean(field.flags & 4));
            if (canvas.dataset.wide !== wide) {
                canvas.dataset.wide = wide;
                const { width, height } = canvas.getBoundingClientRect();
                const ratio = window.devicePixelRatio;
                const w = Math.round(width * ratio), h = Math.round(height * ratio);
                if (w && h && (w !== canvas.width || h !== canvas.height)) {
                    resize({ width: w, height: h });
                    return;
                }
            }
            draw();
        },
        options(display) {
            const fit = display.display_fit === "whole";
            if (filter === display.display_filter && sharpness === display.sharpness && whole === fit) return;
            whole = fit;
            filter = display.display_filter;
            sharpness = display.sharpness;
            draw();
        },
    };
}
