// An optional, origin-local list of draw state for the next visit. A hit
// only schedules compilation. Draws always use the renderer's own keys.
const LIMIT = 512;

export function pipelineCache(key) {
    let db, opening;
    let descriptions = [];
    let replay = [];
    let index = 0;
    let fields = 0;

    function openCache() {
        try {
            const open = indexedDB.open("alchemii-pipelines", 1);
            opening = true;
            open.onupgradeneeded = () => open.result.createObjectStore("pipelines");
            open.onsuccess = () => {
                db = open.result;
                db.onversionchange = () => { db.close(); db = undefined; };
                const read = db.transaction("pipelines").objectStore("pipelines").get(key);
                read.onsuccess = () => {
                    if (!Array.isArray(read.result)) return;
                    descriptions = read.result.slice(-LIMIT).filter(words =>
                        words instanceof Uint32Array && words.length <= 256);
                    replay = descriptions;
                };
            };
        } catch {
            // First use builds the exact same pipelines without storage.
        }
    }

    return {
        restart() {
            if (!opening) openCache();
            replay = descriptions;
            index = fields = 0;
        },
        field(renderer) {
            // Between packets, with no reply pending. Spread compilation over the first fields.
            if (index < replay.length) renderer.warm_pipeline(replay[index++]);
            if (++fields % 120 !== 0 || !db) return;
            const pending = [];
            let words;
            while ((words = renderer.take_pipeline_description())) pending.push(words);
            if (!pending.length) return;
            descriptions = descriptions.concat(pending.reverse()).slice(-LIMIT);
            try {
                db.transaction("pipelines", "readwrite").objectStore("pipelines").put(descriptions, key);
            } catch {
                db.close();
                db = undefined;
            }
        },
    };
}
