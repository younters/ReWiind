import assert from "node:assert/strict";
import { checkFeatures } from "../../web/shared.mjs";

globalThis.crossOriginIsolated = true;
const validate = WebAssembly.validate;
checkFeatures();
const features = ["sign extension", "non-trapping", "mutable globals", "multivalue", "tail calls", "SIMD128", "bulk memory"];
for (const [missing, feature] of features.entries()) {
    let index = 0;
    WebAssembly.validate = bytes => index++ !== missing && validate(bytes);
    assert.throws(checkFeatures, new RegExp(feature));
}
WebAssembly.validate = validate;
