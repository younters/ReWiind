// Spec 06 acceptance 8 and 09 acceptance 8 for the browser's display form without a browser:
// supported choices per capability, effective fallbacks for imported values, precedence
// of per-disc overrides over global values, and storage that travels with the disc.
// Usage: node display-settings-check.mjs PATH_TO_display-settings.mjs
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const { combineDisplayEdits, displayIdentity, displayUnavailable, resolveDisplay } =
    await import(pathToFileURL(resolve(process.argv[2])).href);
const assert = (condition, message) => { if (!condition) throw new Error(message); };
const equal = (actual, expected, message) =>
    assert(JSON.stringify(actual) === JSON.stringify(expected), `${message}: ${JSON.stringify(actual)}`);

const full = { maxTextureSize: 16384, samples: [1, 4] };
const reduced = { maxTextureSize: 2048, samples: [1] };
const id = displayIdentity({ id: "TEST01", discNumber: 0, revision: 2 });
const other = displayIdentity({ id: "TEST02", discNumber: 0, revision: 0 });
assert(displayIdentity({ id: "0001000154455354", discNumber: 0, revision: 0, channel: true }), "a channel is known by its title");
assert(!displayIdentity({ id: "TEST01", discNumber: 0, revision: 2, channel: true }), "a channel has no disc identity");

// Defaults on a supported WebGPU setup.
let result = resolveDisplay({}, {}, id, full);
equal(result.effective.renderer, "gpu", "automatic renderer uses WebGPU");
equal([result.effective.scale, result.effective.msaa, result.effective.anisotropy], [1, 1, 1], "defaults");
equal(result.effective.display_widescreen, "off", "widescreen default");
assert(Object.keys(result.reasons).length === 0, "no reasons for defaults");

// Performance pacing is off by default and accepts only sleep or spin.
equal(result.effective.pacing, "sleep", "pacing default");
equal(resolveDisplay({ pacing: "spin" }, {}, id, full).effective.pacing, "spin", "spin pacing");
equal(resolveDisplay({ pacing: "busy" }, {}, id, full).effective.pacing, "sleep", "invalid pacing ignored");

// Supported sample counts: WebGPU offers only 1 or 4 in the form.
assert(displayUnavailable("msaa", 2, result.effective, true, full), "2x MSAA is disabled");
assert(displayUnavailable("msaa", 8, result.effective, true, full), "8x MSAA is disabled");
assert(!displayUnavailable("msaa", 4, result.effective, true, full), "4x MSAA is available");
assert(!displayUnavailable("anisotropy", 16, result.effective, true, full), "anisotropy may be lowered silently");
assert(displayUnavailable("texture_pack", "Pack", result.effective, true, full), "texture controls are desktop-only");
assert(displayUnavailable("texture_dump", true, result.effective, true, full), "texture dumping is desktop-only");
assert(displayUnavailable("vsync", "on", result.effective, true, full), "VSync belongs to the compositor");

// The software fallback offers only scale 1, no MSAA and aspect-only widescreen.
const software = resolveDisplay({ renderer: "software", scale: 3, msaa: 4, display_widescreen: "auto" }, {}, id, full);
equal(software.effective.renderer, "software", "software renderer");
equal([software.effective.scale, software.effective.msaa, software.effective.display_widescreen], [1, 1, "aspect"], "software fallbacks");
assert(software.request.scale === 3 && software.reasons.scale, "the saved request is kept with a reason");
const none = resolveDisplay({ renderer: "gpu" }, {}, id, undefined);
equal(none.effective.renderer, "software", "no WebGPU falls back");
assert(none.reasons.renderer, "unavailable GPU reports a reason");

// The device's maximum texture size limits the scale and Full widescreen.
const small = resolveDisplay({ scale: 4 }, {}, id, reduced);
equal(small.effective.scale, 3, "scale is lowered to the largest size that fits");
assert(small.reasons.scale, "limit reason reported");
assert(displayUnavailable("scale", 4, { scale: 1, display_widescreen: "off" }, true, reduced), "scale 4 exceeds 2048");
const wideLimited = resolveDisplay({ display_widescreen: "auto" }, {}, id, { maxTextureSize: 800, samples: [1] });
equal(wideLimited.effective.display_widescreen, "aspect", "Full falls back to Aspect only");

// Imported values that the destination cannot honour keep their request and resolve lower.
const imported = resolveDisplay({}, { display_overrides: [{ ...id, display: { msaa: 8, scale: 2 } }] }, id, full);
equal(imported.effective.msaa, 4, "8x MSAA resolves to 4x");
equal(imported.request.msaa, 8, "the imported request is kept");

// Precedence: per-disc over global, and inheritance after clearing.
const global = { scale: 2, msaa: 4, frame_pacing: "guest" };
let settings = combineDisplayEdits({}, id, { scale: 3 });
equal(resolveDisplay(global, settings, id, full).effective.scale, 3, "override wins");
equal(resolveDisplay(global, settings, other, full).effective.scale, 2, "other discs inherit");
settings = combineDisplayEdits(settings, other, { scale: 4 });
equal(resolveDisplay(global, settings, id, full).effective.scale, 3, "overrides are per disc");
settings = combineDisplayEdits(settings, id, { scale: undefined });
equal(resolveDisplay(global, settings, id, full).effective.scale, 2, "clearing inherits");
assert(!settings.display_overrides.some(row => row.disc_id === id.disc_id), "an empty override row is removed");

// Invalid rows and duplicates: the last matching row wins and unknown row fields survive edits.
const rows = {
    display_overrides: [
        { ...id, display: { scale: 2 } },
        { ...id, disc_number: "0", display: { scale: 4 } },
        { ...id, future: true, display: { scale: 3, msaa: 7 } },
    ],
};
equal(resolveDisplay({}, rows, id, full).effective.scale, 3, "last duplicate wins");
equal(resolveDisplay({}, rows, id, full).effective.msaa, 1, "invalid values are ignored");
const edited = combineDisplayEdits(rows, id, { msaa: 4 });
assert(edited.display_overrides.at(-1).future === true, "unknown row fields are preserved");
assert(edited.display_overrides.length === 2, "the edited disc keeps one row beside the invalid one");

// VSync On with Immediate resolves to a usable policy.
const conflict = resolveDisplay({ vsync: "on", frame_pacing: "immediate" }, {}, id, full);
assert(conflict.reasons.frame_pacing || conflict.reasons.vsync, "the conflict is reported");

// Overrides live in the disc's settings, which the archive carries, and global values do not.
const exported = JSON.parse(JSON.stringify(combineDisplayEdits({ language: 1 }, id, { scale: 2, display_widescreen: "aspect" })));
const destination = resolveDisplay({ display_widescreen: "off", msaa: 4 }, exported, id, full);
equal([destination.effective.scale, destination.effective.display_widescreen], [2, "aspect"], "overrides travel with the disc");
equal(destination.effective.msaa, 4, "absent values inherit from the destination");
console.log("Display settings: capabilities, precedence, imported values and overrides passed");

const filter = resolveDisplay({ display_filter: "spatial", sharpness: 0.73 },
    combineDisplayEdits({}, id, { display_filter: "nearest" }), id, undefined);
equal([filter.effective.display_filter, filter.effective.sharpness], ["nearest", 0.73], "software filter inheritance");
const filterEdits = combineDisplayEdits({}, id, { display_filter: "spatial", sharpness: 0.9 });
const changed = combineDisplayEdits(filterEdits, id, { display_filter: "bilinear" });
equal(resolveDisplay({}, changed, id, full).effective.sharpness, 0.9, "sharpness kept while switched away");
equal(resolveDisplay({ sharpness: "0.9" }, {}, id, full).effective.sharpness, 0.5, "sharpness must be numeric");
equal(resolveDisplay({ display_filter: "unknown" }, {}, id, full).effective.display_filter,
    "sharp-bilinear", "invalid filter falls back to the default");
