// The engine can share compiled code for the cloned module. The temporary
// instance has its own memory and no access to the game, input or renderer.
self.onmessage = async ({ data: module }) => {
    const warm = async () => {
        const unavailable = () => { throw new Error("Unexpected host call during warm-up"); };
        const alchemii = Object.fromEntries(WebAssembly.Module.imports(module).map(({ name }) => [name, unavailable]));
        const { exports } = await WebAssembly.instantiate(module, { alchemii });
        exports.alchemii_warm_profile();
    };
    try {
        if (self.scheduler?.postTask) await scheduler.postTask(warm, { priority: "background" });
        else await warm();
        self.postMessage("done");
    } finally {
        self.close();
    }
};
