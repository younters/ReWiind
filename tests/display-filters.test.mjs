import assert from "node:assert/strict";
import test from "node:test";
import { combineDisplayEdits, resolveDisplay } from "../web/display-settings.mjs";
import { crtStrength, filterPlan, softwarePresenter } from "../web/picture-filter.mjs";

const id = { disc_id: "TEST01", disc_number: 0, revision: 0 };
const modes = ["tv", "monitor", "arcade", "scanlines"];

test("older settings default to off and the disc can inherit the global preset again", () => {
    const initial = { display_filter: "nearest" };
    assert.equal(resolveDisplay(initial, {}, id).effective.display_crt, "off");
    const global = { ...initial, display_crt: "tv", crt_strength: "light" };
    const own = combineDisplayEdits({}, id, { display_crt: "monitor" });
    const { effective } = resolveDisplay(global, own, id);
    assert.equal(effective.display_crt, "monitor");
    assert.equal(effective.crt_strength, "light");
    assert.equal(effective.display_filter, "nearest");
    const reset = combineDisplayEdits(own, id, { display_crt: undefined });
    assert.equal(resolveDisplay(global, reset, id).effective.display_crt, "tv");
});

function draw(preset, strength, width, height, w, h, value = 128) {
    const rgb = new Uint8Array(width * height * 3).fill(value);
    const rgba = new Uint8ClampedArray(w * h * 4);
    new Uint32Array(rgba.buffer).fill(0xff000000);
    filterPlan(width, height, w, h, false, "nearest", false, preset, strength).draw(rgb, rgba, 0.5);
    return rgba;
}

test("CRT filters stay neutral and leave the letterbox and source pixels alone", () => {
    // A 1200×900 viewport, with 40 pixels of black on either side.
    for (const mode of modes) {
        const image = draw(mode, 1, 320, 240, 1280, 900);
        const sums = [0, 0, 0];
        for (let y = 0; y < 900; y++) {
            const row = y * 1280 * 4;
            assert.equal(image[row + 39 * 4], 0);
            assert.equal(image[row + 1240 * 4], 0);
            for (let i = row + 40 * 4; i < row + 1240 * 4; i += 4) {
                for (let c = 0; c < 3; c++) sums[c] += image[i + c];
                assert.equal(image[i + 3], 255);
            }
        }
        const average = sums.map(n => n / (1200 * 900));
        assert.ok(Math.max(...average) - Math.min(...average) < 0.05, mode);
        assert.ok(average.every(v => Math.abs(v - 128) < 3), mode);
        assert.ok(draw(mode, 1.45, 320, 240, 640, 480, 0).every((v, i) => v === (i % 4 === 3 ? 255 : 0)));
    }
});

test("a subpixel scanline fades away and a resolved beam responds to strength", () => {
    const depth = image => {
        let lo = 255, hi = 0;
        for (let i = 0; i < image.length; i += 4) {
            lo = Math.min(lo, image[i]);
            hi = Math.max(hi, image[i]);
        }
        return hi - lo;
    };
    assert.equal(depth(draw("scanlines", 1, 640, 480, 960, 720)), 0);
    const line = strength => depth(draw("scanlines", crtStrength(strength), 160, 120, 640, 480));
    assert.ok(line("strong") > line("standard") && line("standard") > line("light") && line("light") > 0);
});

test("changing a filter repaints an already woven frame and switching off restores it", () => {
    let pixels;
    const context = {
        createImageData: (w, h) => ({ data: new Uint8ClampedArray(w * h * 4) }),
        putImageData: image => { pixels = image.data.slice(); },
    };
    const presenter = softwarePresenter({ width: 640, height: 480, dataset: { wide: "false" }, getContext: () => context });
    const field = n => new Uint8Array(160 * 60 * 3).fill(n);
    const rgb = field(96), previous = field(176);
    const settings = { display_fit: "fill", display_filter: "nearest", sharpness: 0.5 };
    presenter.options(settings);
    presenter.field({ width: 160, height: 60, flags: 0, rgb, previous });
    const original = pixels;
    for (const mode of modes) {
        presenter.options({ ...settings, display_crt: mode });
        assert.notDeepEqual(pixels, original);
        const standard = pixels;
        presenter.options({ ...settings, display_crt: mode, crt_strength: "strong" });
        assert.notDeepEqual(pixels, standard);
    }
    presenter.options(settings);
    assert.deepEqual(pixels, original);
    assert.deepEqual(rgb, field(96));
    assert.deepEqual(previous, field(176));
});
