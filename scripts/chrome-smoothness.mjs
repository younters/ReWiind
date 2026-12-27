// Match Chrome's stderr even when the failing allocation precedes the
// graphics worker's uncaptured-error listener.
export function gpuFailure(log) {
    return log.match(/.*(?:invalid (?:texture|buffer|command ?buffer)|VK_ERROR_OUT_OF_(?:DEVICE|HOST)_MEMORY|context lost via Skia OOM|GPU process exited unexpectedly|SharedImageManager::ProduceDawn.*incompatible).*/i)?.[0];
}

// Installed by DevTools in the paused machine worker. Mark the first step return
// for each delivered field, including the left boundary of the measured window.
export function observeFields(from, to) {
    const instantiate = WebAssembly.instantiate;
    WebAssembly.instantiate = async (...args) => {
        const start = performance.now();
        const instance = await instantiate(...args);
        const e = instance.exports;
        if (!e?.alchemii_step) return instance;
        globalThis.alchemiiInstantiateMs = performance.now() - start;
        let previous;
        function step() {
            const result = e.alchemii_step();
            const field = Number(e.alchemii_metric(3));
            if (field !== previous && field >= from && field <= to) {
                performance.mark("alchemii-field-" + field);
            }
            previous = field;
            return result;
        }
        return { exports: { ...e, alchemii_step: step } };
    };
}

// All trace timestamps are microseconds on Chrome's monotonic clock. Window
// membership is determined by the *end* of an interval, including display gaps.
export function smoothness(events, from, to, paced) {
    const fields = new Map();
    const displays = [];
    const workerCpu = new Map();
    for (const { name, ts, tts } of events) {
        if (name === "Display::FrameDisplayed") displays.push(ts);
        else if (name.startsWith("alchemii-field-")) {
            const field = Number(name.slice("alchemii-field-".length));
            if (fields.has(field)) throw new Error(`duplicate field ${field}`);
            fields.set(field, ts);
            if (Number.isFinite(tts)) workerCpu.set(field, tts);
        }
    }
    const intervals = [];
    for (let i = from; i <= to; ++i) {
        if (!fields.has(i)) throw new Error(`missing field ${i} in Chrome trace`);
        if (i > from) intervals.push(fields.get(i) - fields.get(i - 1));
    }
    function slowest(n) {
        if (intervals.length < n) return null;
        let longest = 0, start;
        for (let i = from; i <= to - n; ++i) {
            const span = fields.get(i + n) - fields.get(i);
            if (span > longest) {
                longest = span;
                start = i + 1;
            }
        }
        return { start, fields_per_s: n * 1e6 / longest };
    }
    const ranked = intervals.toSorted((a, b) => b - a);
    const longest = ranked.slice(0, 15);
    const result = {
        // The window's ends on Chrome's clock, for counters read beside the run.
        from_us: fields.get(from),
        to_us: fields.get(to),
        window_s: (fields.get(to) - fields.get(from)) / 1e6,
        p99_ms: ranked[Math.floor(intervals.length / 100)] / 1000,
        worst_ms: longest[0] / 1000,
        worst_field: from + 1 + intervals.indexOf(longest[0]),
        over_33_37_ms: intervals.filter(us => us > 33370).length,
        over_16_68_ms: intervals.filter(us => us > 16680).length,
        low_15_fields_per_s: longest.length === 15 ? 15e6 / longest.reduce((a, b) => a + b) : null,
        slowest_60: slowest(60),
        slowest_300: slowest(300),
    };
    if (workerCpu.has(from) && workerCpu.has(to)) {
        result.worker_cpu_s = (workerCpu.get(to) - workerCpu.get(from)) / 1e6;
    }
    if (paced) {
        displays.sort((a, b) => a - b);
        let gap = 0, over20 = 0, twoPeriods = 0, atLeast34 = 0, atLeast40 = 0;
        for (let i = 1; i < displays.length; ++i) {
            if (displays[i] > fields.get(from) && displays[i] <= fields.get(to)) {
                const us = displays[i] - displays[i - 1];
                gap = Math.max(gap, us);
                if (us > 20000) ++over20;
                if (us >= 33370) ++twoPeriods;
                if (us >= 34000) ++atLeast34;
                if (us >= 40000) ++atLeast40;
            }
        }
        if (!gap || displays[0] > fields.get(from)) throw new Error("incomplete Chrome display trace");
        result.max_display_gap_ms = gap / 1000;
        result.display_over_20_ms = over20;
        result.display_at_least_33_37_ms = twoPeriods;
        result.display_at_least_34_ms = atLeast34;
        result.display_at_least_40_ms = atLeast40;
    }
    return result;
}
