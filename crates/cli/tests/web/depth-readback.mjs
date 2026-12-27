// Injected into the worker after Graphics.create. Count only staging
// buffers for depth snapshots, excluding synchronous reads and captures.
let processingDepth = false;
let allocations = 0;
const originalCommands = Graphics.prototype.commands;
Graphics.prototype.commands = function (bytes) {
    processingDepth = true;
    try {
        return originalCommands.call(this, bytes);
    } finally {
        processingDepth = false;
    }
};
const createBuffer = GPUDevice.prototype.createBuffer;
GPUDevice.prototype.createBuffer = function (descriptor) {
    if (processingDepth && descriptor.label === "GX read-back") allocations++;
    return createBuffer.call(this, descriptor);
};
let captures = 0;
const originalCapture = Graphics.prototype.capture;
Graphics.prototype.capture = function () {
    if (++captures === 3 && allocations !== 2) {
        throw new Error(`Expected one depth staging pair, got ${allocations} allocations`);
    }
    return originalCapture.call(this);
};
