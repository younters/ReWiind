// Test-only WebGPU fault injection, installed before the device exists. The
// next allocation with this label yields an unusable resource once `shows`
// fields are on the canvas, and its error scope reports that memory ran out.
// A worker that keeps presenting replaces the reported failure with its own.
function injectAllocationFailure(Graphics, label, shows) {
    const device = GPUDevice.prototype;
    const { pushErrorScope, popErrorScope } = device;
    const scopes = [];
    // A capture allocates its staging buffer outside of any command batch.
    const phase = label === "GX read-back" ? "capture" : "commands";
    let running, shown = 0, failed = false;
    device.pushErrorScope = function(filter) {
        scopes.push({ filter });
        return pushErrorScope.call(this, filter);
    };
    device.popErrorScope = function() {
        const { error } = scopes.pop();
        const popped = popErrorScope.call(this);
        return error ? popped.then(() => error) : popped;
    };
    for (const name of ["createTexture", "createBuffer"]) {
        const create = device[name];
        device[name] = function(descriptor) {
            if (failed || running !== phase || shown < shows || descriptor.label !== label) {
                return create.call(this, descriptor);
            }
            failed = true;
            const scope = scopes.findLast(({ filter }) => filter === "out-of-memory");
            scope.error = new GPUOutOfMemoryError("Test allocation failure");
            // No usage at all gives the same invalid handle. Hide the error of its
            // creation, not those of the commands that go on to use it.
            pushErrorScope.call(this, "validation");
            const resource = create.call(this, { ...descriptor, usage: 0 });
            popErrorScope.call(this);
            return resource;
        };
    }
    const { commands, capture, show } = Graphics.prototype;
    Graphics.prototype.commands = function(bytes) {
        running = "commands";
        try { return commands.call(this, bytes); }
        finally { running = undefined; }
    };
    Graphics.prototype.capture = async function() {
        running = "capture";
        try { return await capture.call(this); }
        finally { running = undefined; }
    };
    Graphics.prototype.show = function(field) {
        // A readback retries on its own, so only a failed command must stop here.
        if (failed && phase === "commands") throw new Error("Presented after a failed allocation");
        shown++;
        return show.call(this, field);
    };
}
