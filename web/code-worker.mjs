// Gets and compiles the second file of a Play build (docs/web.md) away from the machine, which goes on meanwhile.
self.onmessage = async ({ data: { url, retry } }) => {
    try {
        // A failed compile can leave a bad response in the HTTP cache.
        const response = await fetch(url, { cache: retry ? "reload" : "default" });
        if (!response.ok) throw new Error(`Wasm download returned HTTP ${response.status}`);
        self.postMessage({ module: await WebAssembly.compileStreaming(response) });
    } catch (error) {
        self.postMessage({ message: String(error?.message ?? error) });
    }
};
