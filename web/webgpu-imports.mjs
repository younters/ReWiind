// WebGPU imports for the browser graphics worker (crates/webgpu). No wasm-bindgen and no wgpu.

const FORMATS = ["rgba8unorm", "bgra8unorm", "depth32float"];
const ADDRESS_MODES = ["clamp-to-edge", "repeat", "mirror-repeat"];
const FILTER_MODES = ["nearest", "linear"];
const MIPMAP_FILTER_MODES = ["nearest", "linear"];
const COMPARE_FUNCTIONS = ["never", "less", "equal", "less-equal", "greater", "not-equal", "greater-equal", "always"];
const BUFFER_BINDING_TYPES = ["uniform", "storage", "read-only-storage"];
const TEXTURE_SAMPLE_TYPES = ["float", "unfilterable-float", "depth", "sint", "uint"];
const SAMPLER_BINDING_TYPES = ["filtering", "non-filtering", "comparison"];
const TEXTURE_VIEW_DIMENSIONS = ["2d"];
const ERROR_FILTERS = ["validation", "out-of-memory", "internal"];
const BLEND_FACTORS = [
    "zero", "one", "src", "one-minus-src", "dst", "one-minus-dst",
    "src-alpha", "one-minus-src-alpha", "dst-alpha", "one-minus-dst-alpha",
];
const BLEND_OPERATIONS = ["add", "subtract", "reverse-subtract", "min", "max"];
const TOPOLOGIES = ["point-list", "line-list", "line-strip", "triangle-list", "triangle-strip"];
const VERTEX_FORMATS = ["float32x4", "float32x3"];
const VERTEX_STEP_MODES = ["vertex", "instance"];
const ASPECTS = ["all", "depth-only"];
const OMITTED = 0xffffffff;
// Handles: slot in the low 20 bits, the slot's generation in the high 12.
const SLOT_BITS = 20;
const SLOT_MASK = (1 << SLOT_BITS) - 1;
const GENERATION_MASK = 0xfff;
// types.Failure.
const FAILED = -1;
const BAD_HANDLE = -2;
const BAD_STREAM = -3;
const BAD_ARGUMENT = -4;
const OUT_OF_RANGE = -5;

class HandleError extends Error {}
class StreamError extends Error {}

const decoder = new TextDecoder();
const encoder = new TextEncoder();

export async function openWebgpu(canvas) {
    if (!navigator.gpu) throw new Error("WebGPU is unavailable");
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) throw new Error("WebGPU adapter is unavailable");
    const device = await adapter.requestDevice();
    const context = canvas.getContext("webgpu");
    if (!context) throw new Error("Could not get a WebGPU canvas context");
    const format = navigator.gpu.getPreferredCanvasFormat();
    context.configure({
        device,
        format,
        alphaMode: "opaque",
        usage: 0x10,
        viewFormats: [],
    });
    const failed = error => {
        const value = error instanceof Error ? error : new Error(String(error));
        if (typeof self.graphicsFailure === "function") self.graphicsFailure(value);
        else console.error("WebGPU failure:", value);
    };
    // The wgpu worker's texts: graphics-worker.mjs's for a lost device, and its uncaptured
    // error handler's `describe` for the rest.
    device.lost.then(info => failed(info?.message || "The graphics device was lost"));
    device.addEventListener("uncapturederror", event => {
        failed(event.error instanceof GPUOutOfMemoryError
            ? "The GPU ran out of memory."
            : event.error?.message || "Uncaptured WebGPU error");
    });
    let info = adapter.info;
    if (!info && typeof adapter.requestAdapterInfo === "function") {
        try { info = await adapter.requestAdapterInfo(); } catch { info = undefined; }
    }
    const adapterInfo = {
        vendor: info?.vendor ?? "",
        architecture: info?.architecture ?? "",
        device: info?.device ?? "",
        description: info?.description ?? "",
        isFallbackAdapter: Boolean(info?.isFallbackAdapter ?? adapter.isFallbackAdapter),
    };
    return {
        device,
        queue: device.queue,
        context,
        format,
        adapter,
        adapterInfo,
    };
}

export function webgpuImports(gpu, getMemory, getExports) {
    const handles = [null];
    const generations = [0];
    const free = [];
    let live = 0;
    let lastFailureCode = 0;
    let lastFailureText = "";
    const pendingReleases = [];
    let memory = null;
    let cachedBuffer = null;
    let view = null;
    let bytes = null;

    function refresh() {
        memory = getMemory();
        if (memory.buffer !== cachedBuffer) {
            cachedBuffer = memory.buffer;
            view = new DataView(cachedBuffer);
            bytes = new Uint8Array(cachedBuffer);
        }
    }

    function failure(name, error, status) {
        console.error(`webgpu ${name}:`, error);
        lastFailureText = `${name}: ${error?.message ?? String(error)}`;
        if (error instanceof HandleError) lastFailureCode = BAD_HANDLE;
        else if (error instanceof StreamError) lastFailureCode = BAD_STREAM;
        else if (error instanceof TypeError) lastFailureCode = BAD_ARGUMENT;
        else if (error instanceof RangeError || error?.name === "OperationError") lastFailureCode = OUT_OF_RANGE;
        else lastFailureCode = FAILED;
        return status;
    }

    function addHandle(object) {
        let slot;
        if (free.length) slot = free.pop();
        else {
            slot = handles.length;
            if (slot > SLOT_MASK) throw new RangeError("WebGPU handle table full");
            handles.push(undefined);
            generations.push(0);
        }
        handles[slot] = object;
        live += 1;
        return ((generations[slot] << SLOT_BITS) | slot) >>> 0;
    }

    // Slot of a live handle, or -1. wasm passes u32 handles as i32.
    function slotOf(id) {
        id >>>= 0;
        const slot = id & SLOT_MASK;
        if (slot === 0 || handles[slot] === undefined || generations[slot] !== id >>> SLOT_BITS) return -1;
        return slot;
    }

    function lookup(id) {
        if (id === 0) throw new HandleError("null WebGPU handle");
        const slot = slotOf(id);
        if (slot < 0) throw new HandleError(`invalid or stale WebGPU handle 0x${(id >>> 0).toString(16)}`);
        return handles[slot];
    }

    function applyReleases() {
        for (let i = 0; i < pendingReleases.length; i++) {
            const id = pendingReleases[i];
            const slot = slotOf(id);
            if (slot < 0) {
                console.error(`webgpu release: stale WebGPU handle 0x${id.toString(16)}`);
                continue;
            }
            handles[slot] = undefined;
            generations[slot] = (generations[slot] + 1) & GENERATION_MASK;
            live -= 1;
            free.push(slot);
        }
        pendingReleases.length = 0;
    }

    function pick(values, index, name) {
        const value = values[index];
        if (value === undefined) throw new TypeError(`unknown ${name} ${index}`);
        return value;
    }

    function decodeString(pointer, length) {
        if (length === 0) return "";
        if (pointer + length > bytes.byteLength) throw new RangeError("string outside wasm memory");
        return decoder.decode(bytes.subarray(pointer, pointer + length));
    }

    function setLabel(target, pointer, length) {
        if (length !== 0) target.label = decodeString(pointer, length);
        return target;
    }

    // types.BufferDesc (20 bytes): 0 label_ptr, 4 label_len, 8 size, 12 usage,
    // 16 mapped_at_creation.
    function decodeBufferDesc(pointer) {
        const desc = {
            size: view.getUint32(pointer + 8, true),
            usage: view.getUint32(pointer + 12, true),
            mappedAtCreation: view.getUint32(pointer + 16, true) !== 0,
        };
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        return desc;
    }

    // types.TextureDesc (36 bytes): 0 label_ptr, 4 label_len, 8 width, 12 height,
    // 16 depth_or_array_layers, 20 mip_level_count, 24 sample_count, 28 format,
    // 32 usage.
    function decodeTextureDesc(pointer) {
        const desc = {
            size: {
                width: view.getUint32(pointer + 8, true),
                height: view.getUint32(pointer + 12, true),
                depthOrArrayLayers: view.getUint32(pointer + 16, true),
            },
            mipLevelCount: view.getUint32(pointer + 20, true),
            sampleCount: view.getUint32(pointer + 24, true),
            format: pick(FORMATS, view.getUint32(pointer + 28, true), "format"),
            usage: view.getUint32(pointer + 32, true),
            dimension: "2d",
            viewFormats: [],
        };
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        return desc;
    }

    // types.TextureViewDesc (32 bytes): 0 label_ptr, 4 label_len, 8 format,
    // 12 aspect, 16 base_mip_level, 20 mip_level_count, 24 base_array_layer,
    // 28 array_layer_count.
    function decodeTextureViewDesc(pointer) {
        const desc = {};
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        const format = view.getUint32(pointer + 8, true);
        const aspect = view.getUint32(pointer + 12, true);
        const baseMip = view.getUint32(pointer + 16, true);
        const mipCount = view.getUint32(pointer + 20, true);
        const baseLayer = view.getUint32(pointer + 24, true);
        const layerCount = view.getUint32(pointer + 28, true);
        if (format !== OMITTED) desc.format = pick(FORMATS, format, "format");
        if (aspect !== OMITTED) desc.aspect = pick(ASPECTS, aspect, "aspect");
        if (baseMip !== OMITTED) desc.baseMipLevel = baseMip;
        if (mipCount !== OMITTED) desc.mipLevelCount = mipCount;
        if (baseLayer !== OMITTED) desc.baseArrayLayer = baseLayer;
        if (layerCount !== OMITTED) desc.arrayLayerCount = layerCount;
        return desc;
    }

    // types.SamplerDesc (48 bytes): 0 label_ptr, 4 label_len, 8 address_mode_u,
    // 12 address_mode_v, 16 address_mode_w, 20 mag_filter, 24 min_filter,
    // 28 mipmap_filter, 32 lod_min_clamp (f32), 36 lod_max_clamp (f32),
    // 40 max_anisotropy, 44 compare.
    function decodeSamplerDesc(pointer) {
        const desc = {
            addressModeU: pick(ADDRESS_MODES, view.getUint32(pointer + 8, true), "address mode"),
            addressModeV: pick(ADDRESS_MODES, view.getUint32(pointer + 12, true), "address mode"),
            addressModeW: pick(ADDRESS_MODES, view.getUint32(pointer + 16, true), "address mode"),
            magFilter: pick(FILTER_MODES, view.getUint32(pointer + 20, true), "filter"),
            minFilter: pick(FILTER_MODES, view.getUint32(pointer + 24, true), "filter"),
            mipmapFilter: pick(MIPMAP_FILTER_MODES, view.getUint32(pointer + 28, true), "mipmap filter"),
            lodMinClamp: view.getFloat32(pointer + 32, true),
            lodMaxClamp: view.getFloat32(pointer + 36, true),
            maxAnisotropy: view.getUint32(pointer + 40, true) || 1,
        };
        const compare = view.getUint32(pointer + 44, true);
        if (compare !== OMITTED) desc.compare = pick(COMPARE_FUNCTIONS, compare, "compare");
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        return desc;
    }

    // types.BindGroupLayoutEntry (36 bytes): 0 binding, 4 visibility, 8 kind,
    // 12 buffer_type, 16 has_dynamic_offset, 20 min_binding_size,
    // 24 texture_sample_type, 28 multisampled, 32 sampler_type.
    // types.BindGroupLayoutDesc (16 bytes): 0 label_ptr, 4 label_len,
    // 8 entries_ptr, 12 entries_len.
    function decodeBindGroupLayoutDesc(pointer) {
        const entriesPointer = view.getUint32(pointer + 8, true);
        const entriesLength = view.getUint32(pointer + 12, true);
        const entries = [];
        for (let i = 0; i < entriesLength; i++) {
            const at = entriesPointer + i * 36;
            const entry = {
                binding: view.getUint32(at + 0, true),
                visibility: view.getUint32(at + 4, true),
            };
            const kind = view.getUint32(at + 8, true);
            if (kind === 0) {
                const buffer = {
                    type: pick(BUFFER_BINDING_TYPES, view.getUint32(at + 12, true), "buffer binding type"),
                    hasDynamicOffset: view.getUint32(at + 16, true) !== 0,
                };
                const minSize = view.getUint32(at + 20, true);
                if (minSize !== 0) buffer.minBindingSize = minSize;
                entry.buffer = buffer;
            } else if (kind === 1) {
                entry.texture = {
                    sampleType: pick(TEXTURE_SAMPLE_TYPES, view.getUint32(at + 24, true), "texture sample type"),
                    viewDimension: pick(TEXTURE_VIEW_DIMENSIONS, 0, "texture view dimension"),
                    multisampled: view.getUint32(at + 28, true) !== 0,
                };
            } else if (kind === 2) {
                entry.sampler = {
                    type: pick(SAMPLER_BINDING_TYPES, view.getUint32(at + 32, true), "sampler binding type"),
                };
            } else {
                throw new TypeError(`unknown binding kind ${kind}`);
            }
            entries.push(entry);
        }
        const desc = { entries };
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        return desc;
    }

    // types.BindGroupEntry (20 bytes): 0 binding, 4 kind, 8 handle, 12 offset,
    // 16 size.
    // types.BindGroupDesc (20 bytes): 0 label_ptr, 4 label_len, 8 layout,
    // 12 entries_ptr, 16 entries_len.
    function decodeBindGroupDesc(pointer) {
        const entriesPointer = view.getUint32(pointer + 12, true);
        const entriesLength = view.getUint32(pointer + 16, true);
        const entries = [];
        for (let i = 0; i < entriesLength; i++) {
            const at = entriesPointer + i * 20;
            const binding = view.getUint32(at + 0, true);
            const kind = view.getUint32(at + 4, true);
            const handle = lookup(view.getUint32(at + 8, true));
            let resource = handle;
            if (kind === 0) {
                const buffer = {
                    buffer: handle,
                    offset: view.getUint32(at + 12, true),
                };
                const size = view.getUint32(at + 16, true);
                if (size !== OMITTED) buffer.size = size;
                resource = buffer;
            } else if (kind !== 1 && kind !== 2) {
                throw new TypeError(`unknown binding kind ${kind}`);
            }
            entries.push({ binding, resource });
        }
        const desc = {
            layout: lookup(view.getUint32(pointer + 8, true)),
            entries,
        };
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        return desc;
    }

    // types.PipelineLayoutDesc (16 bytes): 0 label_ptr, 4 label_len,
    // 8 layouts_ptr, 12 layouts_len.
    function decodePipelineLayoutDesc(pointer) {
        const layoutsPointer = view.getUint32(pointer + 8, true);
        const layoutsLength = view.getUint32(pointer + 12, true);
        const bindGroupLayouts = [];
        for (let i = 0; i < layoutsLength; i++) {
            bindGroupLayouts.push(lookup(view.getUint32(layoutsPointer + i * 4, true)));
        }
        const desc = { bindGroupLayouts };
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        return desc;
    }

    // types.ShaderModuleDesc (16 bytes): 0 label_ptr, 4 label_len, 8 code_ptr,
    // 12 code_len.
    function decodeShaderModuleDesc(pointer) {
        const desc = {
            code: decodeString(view.getUint32(pointer + 8, true), view.getUint32(pointer + 12, true)),
        };
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        return desc;
    }

    // types.ConstantEntry (16 bytes): 0 name_ptr, 4 name_len, 8 value (f64).
    function decodeConstants(pointer, length) {
        if (length === 0) return undefined;
        const constants = {};
        for (let i = 0; i < length; i++) {
            const at = pointer + i * 16;
            constants[decodeString(view.getUint32(at + 0, true), view.getUint32(at + 4, true))] =
                view.getFloat64(at + 8, true);
        }
        return constants;
    }

    // types.VertexAttribute (12 bytes): 0 format, 4 offset, 8 shader_location.
    function decodeAttributes(pointer, length) {
        const attributes = [];
        for (let i = 0; i < length; i++) {
            const at = pointer + i * 12;
            attributes.push({
                format: pick(VERTEX_FORMATS, view.getUint32(at + 0, true), "vertex format"),
                offset: view.getUint32(at + 4, true),
                shaderLocation: view.getUint32(at + 8, true),
            });
        }
        return attributes;
    }

    // types.ColorTargetState (36 bytes): 0 format, 4 blend_enabled, 8 color_op,
    // 12 color_src_factor, 16 color_dst_factor, 20 alpha_op,
    // 24 alpha_src_factor, 28 alpha_dst_factor, 32 write_mask.
    function decodeTargets(pointer, length) {
        const targets = [];
        for (let i = 0; i < length; i++) {
            const at = pointer + i * 36;
            const target = {
                format: pick(FORMATS, view.getUint32(at + 0, true), "format"),
                writeMask: view.getUint32(at + 32, true),
            };
            if (view.getUint32(at + 4, true) !== 0) {
                target.blend = {
                    color: {
                        srcFactor: pick(BLEND_FACTORS, view.getUint32(at + 12, true), "blend factor"),
                        dstFactor: pick(BLEND_FACTORS, view.getUint32(at + 16, true), "blend factor"),
                        operation: pick(BLEND_OPERATIONS, view.getUint32(at + 8, true), "blend operation"),
                    },
                    alpha: {
                        srcFactor: pick(BLEND_FACTORS, view.getUint32(at + 24, true), "blend factor"),
                        dstFactor: pick(BLEND_FACTORS, view.getUint32(at + 28, true), "blend factor"),
                        operation: pick(BLEND_OPERATIONS, view.getUint32(at + 20, true), "blend operation"),
                    },
                };
            }
            targets.push(target);
        }
        return targets;
    }

    // types.RenderPipelineDesc (108 bytes): 0 label_ptr, 4 label_len, 8 layout,
    // 12 vertex_module, 16 vertex_entry_ptr, 20 vertex_entry_len,
    // 24 vertex_constants_ptr, 28 vertex_constants_len, 32 vertex_buffer_count,
    // 36 vertex_array_stride, 40 vertex_step_mode, 44 vertex_attributes_ptr,
    // 48 vertex_attributes_len, 52 has_fragment, 56 fragment_module,
    // 60 fragment_entry_ptr, 64 fragment_entry_len, 68 fragment_constants_ptr,
    // 72 fragment_constants_len, 76 fragment_targets_ptr,
    // 80 fragment_targets_len, 84 topology, 88 sample_count,
    // 92 has_depth_stencil, 96 depth_format, 100 depth_write_enabled,
    // 104 depth_compare.
    function decodeRenderPipelineDesc(pointer) {
        const layoutId = view.getUint32(pointer + 8, true);
        const layout = layoutId === 0 ? "auto" : lookup(layoutId);
        const vertex = {
            module: lookup(view.getUint32(pointer + 12, true)),
            entryPoint: decodeString(view.getUint32(pointer + 16, true), view.getUint32(pointer + 20, true)),
        };
        const vertexConstants = decodeConstants(
            view.getUint32(pointer + 24, true), view.getUint32(pointer + 28, true));
        if (vertexConstants) vertex.constants = vertexConstants;
        const bufferCount = view.getUint32(pointer + 32, true);
        if (bufferCount > 1) throw new TypeError("at most one vertex buffer");
        if (bufferCount === 1) {
            vertex.buffers = [{
                arrayStride: view.getUint32(pointer + 36, true),
                stepMode: pick(VERTEX_STEP_MODES, view.getUint32(pointer + 40, true), "step mode"),
                attributes: decodeAttributes(
                    view.getUint32(pointer + 44, true), view.getUint32(pointer + 48, true)),
            }];
        } else {
            vertex.buffers = [];
        }
        const desc = { layout, vertex };
        setLabel(desc, view.getUint32(pointer + 0, true), view.getUint32(pointer + 4, true));
        if (view.getUint32(pointer + 52, true) !== 0) {
            const fragment = {
                module: lookup(view.getUint32(pointer + 56, true)),
                entryPoint: decodeString(view.getUint32(pointer + 60, true), view.getUint32(pointer + 64, true)),
                targets: decodeTargets(
                    view.getUint32(pointer + 76, true), view.getUint32(pointer + 80, true)),
            };
            const fragmentConstants = decodeConstants(
                view.getUint32(pointer + 68, true), view.getUint32(pointer + 72, true));
            if (fragmentConstants) fragment.constants = fragmentConstants;
            desc.fragment = fragment;
        }
        desc.primitive = {
            topology: pick(TOPOLOGIES, view.getUint32(pointer + 84, true), "topology"),
            frontFace: "ccw",
            cullMode: "none",
        };
        desc.multisample = {
            count: view.getUint32(pointer + 88, true),
            mask: 0xffffffff,
            alphaToCoverageEnabled: false,
        };
        if (view.getUint32(pointer + 92, true) !== 0) {
            desc.depthStencil = {
                format: pick(FORMATS, view.getUint32(pointer + 96, true), "depth format"),
                depthWriteEnabled: view.getUint32(pointer + 100, true) !== 0,
                depthCompare: pick(COMPARE_FUNCTIONS, view.getUint32(pointer + 104, true), "compare"),
            };
        }
        return desc;
    }

    // A throw here is a Rust panic in a settle callback: it fails the run.
    function settle(token, status, value) {
        try {
            getExports().alchemii_webgpu_settled(token, status, value);
        } catch (error) {
            console.error("webgpu settle:", error);
            if (typeof self.graphicsFailure === "function") {
                self.graphicsFailure(error instanceof Error ? error : new Error(String(error)));
            } else {
                throw error;
            }
        }
    }

    function limit(id) {
        try {
            const limits = gpu.device.limits;
            let value;
            if (id === 0) value = limits.maxTextureDimension2D;
            else if (id === 1) value = limits.minUniformBufferOffsetAlignment;
            else if (id === 2) value = limits.maxBufferSize;
            else throw new RangeError(`unknown limit ${id}`);
            if (typeof value !== "number" || !Number.isFinite(value)) throw new TypeError("limit is not a number");
            return Math.min(Math.max(0, Math.floor(value)), 0xffffffff);
        } catch (error) {
            return failure("limit", error, 0);
        }
    }

    function release(handle) {
        handle >>>= 0;
        if (handle === 0) return 0;
        if (slotOf(handle) < 0) {
            lastFailureCode = BAD_HANDLE;
            console.error(`webgpu release: stale WebGPU handle 0x${handle.toString(16)}`);
            return BAD_HANDLE;
        }
        pendingReleases.push(handle);
        return 0;
    }

    function destroyBuffer(bufferId) {
        try {
            lookup(bufferId).destroy();
            return 0;
        } catch (error) {
            return failure("destroyBuffer", error, -1);
        }
    }

    function destroyTexture(textureId) {
        try {
            lookup(textureId).destroy();
            return 0;
        } catch (error) {
            return failure("destroyTexture", error, -1);
        }
    }

    function createBuffer(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createBuffer(decodeBufferDesc(descPtr)));
        } catch (error) {
            return failure("createBuffer", error, 0);
        }
    }

    function createBufferInit(descPtr, dataPtr, dataLen) {
        try {
            refresh();
            const desc = decodeBufferDesc(descPtr);
            const size = Math.ceil(desc.size / 4) * 4;
            if (dataLen > size) throw new RangeError("initial buffer data exceeds buffer size");
            if (dataPtr + dataLen > bytes.byteLength) throw new RangeError("initial data outside wasm memory");
            const bufferDesc = {
                size,
                usage: desc.usage,
                mappedAtCreation: true,
            };
            if (desc.label !== undefined) bufferDesc.label = desc.label;
            const buffer = gpu.device.createBuffer(bufferDesc);
            try {
                if (dataLen > 0) {
                    const mapped = new Uint8Array(buffer.getMappedRange());
                    if (dataLen > mapped.length) throw new RangeError("mapped range shorter than data");
                    mapped.set(bytes.subarray(dataPtr, dataPtr + dataLen));
                }
            } catch (error) {
                try { buffer.unmap(); } catch {}
                try { buffer.destroy(); } catch {}
                throw error;
            }
            buffer.unmap();
            return addHandle(buffer);
        } catch (error) {
            return failure("createBufferInit", error, 0);
        }
    }

    function createTexture(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createTexture(decodeTextureDesc(descPtr)));
        } catch (error) {
            return failure("createTexture", error, 0);
        }
    }

    function createTextureView(textureId, descPtr) {
        try {
            refresh();
            const texture = lookup(textureId);
            const desc = decodeTextureViewDesc(descPtr);
            return addHandle(texture.createView(desc));
        } catch (error) {
            return failure("createTextureView", error, 0);
        }
    }

    function createSampler(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createSampler(decodeSamplerDesc(descPtr)));
        } catch (error) {
            return failure("createSampler", error, 0);
        }
    }

    function writeBuffer(bufferId, offset, dataPtr, size) {
        try {
            refresh();
            gpu.queue.writeBuffer(lookup(bufferId), offset, memory.buffer, dataPtr, size);
            return 0;
        } catch (error) {
            return failure("writeBuffer", error, -1);
        }
    }

    function writeTexture(textureId, mipLevel, originX, originY, width, height, dataPtr, bytesPerRow) {
        try {
            refresh();
            const bytesNeeded = bytesPerRow * height;
            const data = new Uint8Array(memory.buffer, dataPtr, bytesNeeded);
            gpu.queue.writeTexture(
                {
                    texture: lookup(textureId),
                    mipLevel,
                    origin: { x: originX, y: originY, z: 0 },
                },
                data,
                { offset: 0, bytesPerRow, rowsPerImage: height },
                { width, height, depthOrArrayLayers: 1 },
            );
            return 0;
        } catch (error) {
            return failure("writeTexture", error, -1);
        }
    }

    function createBindGroupLayout(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createBindGroupLayout(decodeBindGroupLayoutDesc(descPtr)));
        } catch (error) {
            return failure("createBindGroupLayout", error, 0);
        }
    }

    function createBindGroup(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createBindGroup(decodeBindGroupDesc(descPtr)));
        } catch (error) {
            return failure("createBindGroup", error, 0);
        }
    }

    function createPipelineLayout(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createPipelineLayout(decodePipelineLayoutDesc(descPtr)));
        } catch (error) {
            return failure("createPipelineLayout", error, 0);
        }
    }

    function createShaderModule(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createShaderModule(decodeShaderModuleDesc(descPtr)));
        } catch (error) {
            return failure("createShaderModule", error, 0);
        }
    }

    function createRenderPipeline(descPtr) {
        try {
            refresh();
            return addHandle(gpu.device.createRenderPipeline(decodeRenderPipelineDesc(descPtr)));
        } catch (error) {
            return failure("createRenderPipeline", error, 0);
        }
    }

    function createRenderPipelineAsync(descPtr, token) {
        try {
            refresh();
            const desc = decodeRenderPipelineDesc(descPtr);
            gpu.device.createRenderPipelineAsync(desc).then(pipeline => {
                try {
                    settle(token, 0, addHandle(pipeline));
                } catch (error) {
                    console.error("webgpu createRenderPipelineAsync settle:", error);
                    settle(token, -1, 0);
                }
            }, error => {
                console.warn("webgpu createRenderPipelineAsync rejected:", error);
                settle(token, -1, 0);
            });
            return 0;
        } catch (error) {
            return failure("createRenderPipelineAsync", error, -1);
        }
    }

    function getBindGroupLayout(pipelineId, index) {
        try {
            return addHandle(lookup(pipelineId).getBindGroupLayout(index));
        } catch (error) {
            return failure("getBindGroupLayout", error, 0);
        }
    }

    // Returns the command buffer handle, or 0 when replay threw (the reason is
    // in lastFailure). Validation errors land in the open error scope instead.
    function finishEncoder(streamPointer, streamLength) {
        try {
            refresh();
            streamPointer >>>= 0;
            const encoder = gpu.device.createCommandEncoder();
            let pass = null;
            let position = streamPointer;
            const end = streamPointer + streamLength;
            while (position < end) {
                const opcode = view.getUint32(position, true);
                position += 4;
                if ((opcode === 1 || opcode > 10) !== (pass === null)) {
                    throw new StreamError(`command ${opcode} ${pass === null ? "outside" : "inside"} a render pass`);
                }
                if (opcode === 1) {
                    const colorView = lookup(view.getUint32(position, true));
                    position += 4;
                    const colorLoad = view.getUint32(position, true);
                    position += 4;
                    position = (position + 7) & ~7;
                    const r = view.getFloat64(position, true); position += 8;
                    position = (position + 7) & ~7;
                    const g = view.getFloat64(position, true); position += 8;
                    position = (position + 7) & ~7;
                    const b = view.getFloat64(position, true); position += 8;
                    position = (position + 7) & ~7;
                    const a = view.getFloat64(position, true); position += 8;
                    const depthViewId = view.getUint32(position, true);
                    position += 4;
                    const depthLoad = view.getUint32(position, true);
                    position += 4;
                    const depthClear = view.getFloat32(position, true);
                    position += 4;
                    if (colorLoad > 1 || depthLoad > 1) throw new TypeError("bad load op");
                    const colorClear = colorLoad === 1;
                    const hasDepth = depthViewId !== 0;
                    const depthClearMode = depthLoad === 1;
                    if (colorClear) {
                        colorClearAttachment.view = colorView;
                        clearColor.r = r;
                        clearColor.g = g;
                        clearColor.b = b;
                        clearColor.a = a;
                    } else {
                        colorLoadAttachment.view = colorView;
                    }
                    if (hasDepth) {
                        const depthView = lookup(depthViewId);
                        if (depthClearMode) {
                            depthClearAttachment.view = depthView;
                            depthClearAttachment.depthClearValue = depthClear;
                        } else {
                            depthLoadAttachment.view = depthView;
                        }
                    }
                    const index = ((colorClear ? 1 : 0) << 2) | ((hasDepth ? 1 : 0) << 1) |
                        ((hasDepth && depthClearMode) ? 1 : 0);
                    pass = encoder.beginRenderPass(passDescriptors[index]);
                } else if (opcode === 2) {
                    pass.end();
                    pass = null;
                } else if (opcode === 3) {
                    const pipeline = lookup(view.getUint32(position, true));
                    position += 4;
                    pass.setPipeline(pipeline);
                } else if (opcode === 4) {
                    const index = view.getUint32(position, true); position += 4;
                    const group = lookup(view.getUint32(position, true)); position += 4;
                    const count = view.getUint32(position, true); position += 4;
                    const dynamicOffset = view.getUint32(position, true); position += 4;
                    if (count > 1) throw new TypeError("too many dynamic offsets");
                    if (count === 1) bindGroupOffsets[0] = dynamicOffset;
                    pass.setBindGroup(index, group, bindGroupOffsets, 0, count);
                } else if (opcode === 5) {
                    const slot = view.getUint32(position, true); position += 4;
                    const buffer = lookup(view.getUint32(position, true)); position += 4;
                    const offset = view.getUint32(position, true); position += 4;
                    const size = view.getUint32(position, true); position += 4;
                    if (size === 0) pass.setVertexBuffer(slot, buffer, offset);
                    else pass.setVertexBuffer(slot, buffer, offset, size);
                } else if (opcode === 6) {
                    const buffer = lookup(view.getUint32(position, true)); position += 4;
                    const offset = view.getUint32(position, true); position += 4;
                    const size = view.getUint32(position, true); position += 4;
                    if (size === 0) pass.setIndexBuffer(buffer, "uint32", offset);
                    else pass.setIndexBuffer(buffer, "uint32", offset, size);
                } else if (opcode === 7) {
                    const x = view.getUint32(position, true); position += 4;
                    const y = view.getUint32(position, true); position += 4;
                    const width = view.getUint32(position, true); position += 4;
                    const height = view.getUint32(position, true); position += 4;
                    pass.setScissorRect(x, y, width, height);
                } else if (opcode === 8) {
                    const x = view.getFloat32(position, true); position += 4;
                    const y = view.getFloat32(position, true); position += 4;
                    const width = view.getFloat32(position, true); position += 4;
                    const height = view.getFloat32(position, true); position += 4;
                    const minDepth = view.getFloat32(position, true); position += 4;
                    const maxDepth = view.getFloat32(position, true); position += 4;
                    pass.setViewport(x, y, width, height, minDepth, maxDepth);
                } else if (opcode === 9) {
                    const vertexCount = view.getUint32(position, true); position += 4;
                    const firstVertex = view.getUint32(position, true); position += 4;
                    pass.draw(vertexCount, 1, firstVertex, 0);
                } else if (opcode === 10) {
                    const indexCount = view.getUint32(position, true); position += 4;
                    const firstIndex = view.getUint32(position, true); position += 4;
                    const baseVertex = view.getInt32(position, true); position += 4;
                    pass.drawIndexed(indexCount, 1, firstIndex, baseVertex, 0);
                } else if (opcode === 11) {
                    const sourceTexture = lookup(view.getUint32(position, true)); position += 4;
                    const sourceMip = view.getUint32(position, true); position += 4;
                    const destinationTexture = lookup(view.getUint32(position, true)); position += 4;
                    const destinationMip = view.getUint32(position, true); position += 4;
                    const width = view.getUint32(position, true); position += 4;
                    const height = view.getUint32(position, true); position += 4;
                    copyTextureSource.texture = sourceTexture;
                    copyTextureSource.mipLevel = sourceMip;
                    copyTextureDestination.texture = destinationTexture;
                    copyTextureDestination.mipLevel = destinationMip;
                    copyExtent.width = width;
                    copyExtent.height = height;
                    encoder.copyTextureToTexture(copyTextureSource, copyTextureDestination, copyExtent);
                } else if (opcode === 12 || opcode === 14) {
                    const texture = lookup(view.getUint32(position, true)); position += 4;
                    const mip = view.getUint32(position, true); position += 4;
                    const aspect = view.getUint32(position, true); position += 4;
                    let x = 0, y = 0;
                    if (opcode === 14) {
                        x = view.getUint32(position, true); position += 4;
                        y = view.getUint32(position, true); position += 4;
                    }
                    const buffer = lookup(view.getUint32(position, true)); position += 4;
                    const offset = view.getUint32(position, true); position += 4;
                    const bytesPerRow = view.getUint32(position, true); position += 4;
                    const width = view.getUint32(position, true); position += 4;
                    const height = view.getUint32(position, true); position += 4;
                    copyTextureToBufferSource.texture = texture;
                    copyTextureToBufferSource.mipLevel = mip;
                    copyTextureToBufferSource.aspect = aspect === 1 ? "depth-only" : "all";
                    copyTextureToBufferSource.origin = x === 0 && y === 0 ? origin3d : { x, y, z: 0 };
                    copyTextureToBufferDestination.buffer = buffer;
                    copyTextureToBufferDestination.offset = offset;
                    copyTextureToBufferDestination.bytesPerRow = bytesPerRow;
                    copyTextureToBufferDestination.rowsPerImage = height;
                    copyExtent.width = width;
                    copyExtent.height = height;
                    encoder.copyTextureToBuffer(
                        copyTextureToBufferSource, copyTextureToBufferDestination, copyExtent);
                } else if (opcode === 13) {
                    const source = lookup(view.getUint32(position, true)); position += 4;
                    const sourceOffset = view.getUint32(position, true); position += 4;
                    const destination = lookup(view.getUint32(position, true)); position += 4;
                    const destinationOffset = view.getUint32(position, true); position += 4;
                    const size = view.getUint32(position, true); position += 4;
                    encoder.copyBufferToBuffer(source, sourceOffset, destination, destinationOffset, size);
                } else {
                    throw new StreamError(`unknown command opcode ${opcode}`);
                }
            }
            if (pass !== null) throw new StreamError("unterminated render pass");
            return addHandle(encoder.finish());
        } catch (error) {
            return failure("finishEncoder", error, 0);
        } finally {
            applyReleases();
        }
    }

    function submit(commandBuffersPointer, count) {
        try {
            refresh();
            const commandBuffers = [];
            for (let i = 0; i < count; i++) {
                commandBuffers.push(lookup(view.getUint32(commandBuffersPointer + i * 4, true)));
            }
            gpu.queue.submit(commandBuffers);
            return 0;
        } catch (error) {
            return failure("submit", error, -1);
        }
    }

    function mapRead(bufferId, offset, size, destinationPtr, token) {
        try {
            return mapInto(lookup(bufferId), offset, size, destinationPtr, token);
        } catch (error) {
            return failure("mapRead", error, -1);
        }
    }

    // Maps `buffer` and copies the range to `destinationPtr` in wasm memory, then settles.
    function mapInto(buffer, offset, size, destinationPtr, token) {
        try {
            submitHeld();
            buffer.mapAsync(GPUMapMode.READ, offset, size).then(() => {
                try {
                    if (destinationPtr !== 0) {
                        const mapped = new Uint8Array(buffer.getMappedRange(offset, size));
                        try {
                            refresh();
                            if (destinationPtr + mapped.length > bytes.byteLength) {
                                throw new RangeError("mapRead destination outside wasm memory");
                            }
                            bytes.set(mapped, destinationPtr);
                        } finally {
                            buffer.unmap();
                        }
                    } else {
                        buffer.unmap();
                    }
                    settle(token, 0, 0);
                } catch (error) {
                    try { buffer.unmap(); } catch {}
                    console.error("webgpu mapRead settle:", error);
                    settle(token, -1, 0);
                }
            }, error => {
                console.error("webgpu mapRead failed:", error);
                settle(token, -1, 0);
            });
            return 0;
        } catch (error) {
            return failure("mapInto", error, -1);
        }
    }

    function pushErrorScope(filter) {
        try {
            submitHeld();
            gpu.device.pushErrorScope(pick(ERROR_FILTERS, filter, "error filter"));
            return 0;
        } catch (error) {
            return failure("pushErrorScope", error, -1);
        }
    }

    function writeScopeMessage(messagePointer, messageCapacity, message) {
        refresh();
        const encoded = encoder.encode(message);
        const room = Math.min(messageCapacity, Math.max(0, bytes.byteLength - messagePointer));
        let count = Math.min(encoded.length, room);
        // Cut before a UTF-8 continuation byte so no code point is split.
        if (count < encoded.length) while (count > 0 && (encoded[count] & 0xc0) === 0x80) count--;
        if (count > 0) bytes.set(encoded.subarray(0, count), messagePointer);
        return count;
    }

    function popErrorScope(token, messagePointer, messageCapacity) {
        try {
            submitHeld();
            gpu.device.popErrorScope().then(error => {
                try {
                    if (error === null || error === undefined) {
                        settle(token, 0, 0);
                        return;
                    }
                    let status = 1;
                    const name = error.name ?? error.constructor?.name ?? "";
                    if (name === "GPUOutOfMemoryError") status = 2;
                    else if (name === "GPUInternalError") status = 3;
                    const message = error.message ?? String(error);
                    const count = writeScopeMessage(messagePointer, messageCapacity, message);
                    settle(token, status, count);
                } catch (settleError) {
                    console.error("webgpu popErrorScope settle:", settleError);
                    settle(token, -1, 0);
                }
            }, error => {
                console.error("webgpu popErrorScope rejected:", error);
                try {
                    const message = error?.message ?? String(error);
                    const count = writeScopeMessage(messagePointer, messageCapacity, message);
                    settle(token, -1, count);
                } catch {
                    settle(token, -1, 0);
                }
            });
            return 0;
        } catch (error) {
            return failure("popErrorScope", error, -1);
        }
    }

    function onSubmittedWorkDone(token) {
        try {
            submitHeld();
            gpu.queue.onSubmittedWorkDone().then(() => {
                settle(token, 0, 0);
            }, error => {
                console.error("webgpu onSubmittedWorkDone failed:", error);
                settle(token, -1, 0);
            });
            return 0;
        } catch (error) {
            return failure("onSubmittedWorkDone", error, -1);
        }
    }

    function canvasFormat() {
        try {
            if (gpu.format === "rgba8unorm") return 0;
            if (gpu.format === "bgra8unorm") return 1;
            throw new TypeError(`unsupported canvas format ${gpu.format}`);
        } catch (error) {
            return failure("canvasFormat", error, FAILED);
        }
    }

    function canvasTexture() {
        try {
            return addHandle(gpu.context.getCurrentTexture());
        } catch (error) {
            return failure("canvasTexture", error, 0);
        }
    }

    function handleCount() {
        return live;
    }

    function lastFailure() {
        return lastFailureCode;
    }

    // The last failure's text, written to wasm memory; returns its length.
    function failureText(pointer, capacity) {
        return writeScopeMessage(pointer, capacity, lastFailureText);
    }

    // The packed stream of crates/webgpu/src/backend.rs. Objects live under the indexes of
    // the ids Rust chose, one array per kind. Each record is a header word (opcode in the low byte,
    // operand count above it) and its operands.
    const objects = {
        textures: [],
        samplers: [],
        shaders: [],
        pipelines: [],
        slots: [],
        // vertex, index, uniform chunks, the parameter buffer, then the list buffer that
        // holds all of them since op 34.
        rings: [[], [], [], [], []],
        layouts: [],
    };
    // GPUBufferUsage bits, as numbers so this module loads where WebGPU is absent.
    const MAP_READ = 0x1, COPY_DST = 0x8, INDEX = 0x10, VERTEX = 0x20, UNIFORM = 0x40;
    const RING_USAGES = [VERTEX | COPY_DST, INDEX | COPY_DST, UNIFORM | COPY_DST, UNIFORM | COPY_DST, VERTEX | INDEX | UNIFORM | COPY_DST];
    const LIST_BUFFER_RING = 4;
    const PIPELINE_KINDS = ["gx", "fill", "copy", "blit"];
    const FRAGMENT = 2;
    // Operand counts by opcode. Variable-length records check their own payloads.
    const streamOperandCounts = [
        -1, 7, 1, 1, 1, 9, 1, -1, 1, -1, 1, // 0–10
        2, 1, 1, 3, 1, 4, 9, 14, 0, 1,     // 11–20
        -1, 2, 3, 3, 4, 6, 2, 2, -1, 6,    // 21–30
        10, 0, 4, -1,                      // 31–34
    ];
    const streamOffsets = new Uint32Array(1);
    let commandEncoder = null;
    let pass = null;
    let group = null;
    // Where the current group's uniform chunk starts in its buffer, added to dynamic offsets.
    let groupUniformBase = 0;

    // Finished lists are held and submitted together, as wgpu submitted a field's command
    // buffers in one queue.submit: a submission per list (about 20 a field) made Chrome show
    // fields late. A ring chunk written again while held work reads it gets another buffer
    // from its pool. Held work is submitted before anything that must see it (reads, queue
    // completions, error scopes, destroys, texture writes), at once when it presents to the
    // canvas, and otherwise at the end of the task.
    let held = [];
    const heldRings = [];
    let heldSurface = false;
    let submitQueued = false;

    function submitHeld() {
        if (held.length !== 0) {
            const buffers = held;
            held = [];
            gpu.queue.submit(buffers);
        }
        for (const entry of heldRings) {
            entry.cursor = 0;
            entry.written = false;
        }
        heldRings.length = 0;
        heldSurface = false;
    }

    function submitAtTaskEnd() {
        submitQueued = false;
        try {
            submitHeld();
        } catch (error) {
            console.error("webgpu held submission failed:", error);
            if (typeof self.graphicsFailure === "function") self.graphicsFailure(error);
        }
    }

    function objectAt(array, index, name) {
        const object = array[index];
        if (object === undefined) throw new HandleError(`no ${name} at index ${index}`);
        return object;
    }

    function textureView(entry, base, count) {
        const key = count === 0 ? base : base + count * 65536;
        let made = entry.views.get(key);
        if (made === undefined) {
            const desc = { aspect: "all", baseMipLevel: base, baseArrayLayer: 0 };
            if (count !== 0) desc.mipLevelCount = count;
            made = entry.texture.createView(desc);
            entry.views.set(key, made);
        }
        return made;
    }

    function ringEntry(ring, chunk) {
        const entry = objects.rings[ring][chunk];
        if (entry === undefined || entry.current === null) throw new StreamError(`ring ${ring} has no chunk ${chunk}`);
        return entry;
    }

    // Names the chunk's bytes as `base` onward in `buffer`, until the chunk is next written.
    function placeChunk(ring, chunk, buffer, base) {
        const chunks = objects.rings[ring];
        let entry = chunks[chunk];
        if (entry === undefined) {
            entry = { pool: [], cursor: 0, written: false, current: null, base: 0 };
            chunks[chunk] = entry;
        }
        entry.current = buffer;
        entry.base = base;
    }

    // A chunk's buffer of at least `size` bytes for the next write, sized to a power of two
    // from 64 KiB. A chunk already written since the last submission takes the next buffer of
    // its pool, so held work keeps reading its own bytes. One too small is destroyed; work
    // already submitted with it still completes.
    function ensureRing(ring, chunk, size) {
        const chunks = objects.rings[ring];
        let entry = chunks[chunk];
        if (entry === undefined) {
            entry = { pool: [], cursor: 0, written: false, current: null, base: 0 };
            chunks[chunk] = entry;
        }
        if (entry.written) {
            entry.cursor++;
        } else {
            entry.written = true;
            heldRings.push(entry);
        }
        let slot = entry.pool[entry.cursor];
        if (slot !== undefined && slot.size < size) {
            slot.buffer.destroy();
            slot = undefined;
        }
        if (slot === undefined) {
            let capacity = 65536;
            while (capacity < size) capacity *= 2;
            slot = { buffer: gpu.device.createBuffer({ label: "gfx ring", size: capacity, usage: RING_USAGES[ring] }), size: capacity };
            entry.pool[entry.cursor] = slot;
        }
        entry.current = slot.buffer;
        entry.base = 0;
        return slot.buffer;
    }

    // The bind group layout and pipeline layout of a fixed kind (fill, copy, multisampled
    // copy, GX), made once.
    function kindLayouts(kind, multisampled) {
        const slot = kind === 0 ? 3 : kind === 1 ? 0 : multisampled ? 2 : 1;
        let made = objects.layouts[slot];
        if (made !== undefined) return made;
        const uniform = (binding, dynamic) => ({ binding, visibility: FRAGMENT, buffer: { type: "uniform", hasDynamicOffset: dynamic } });
        const texture = (binding, sampleType, ms) => ({ binding, visibility: FRAGMENT, texture: { sampleType, viewDimension: "2d", multisampled: ms } });
        const sampler = binding => ({ binding, visibility: FRAGMENT, sampler: { type: "filtering" } });
        let entries;
        let label;
        if (kind === 1) {
            entries = [uniform(0, false)];
            label = "GX fill bindings";
        } else if (kind === 2) {
            entries = [texture(0, "unfilterable-float", multisampled), texture(1, "depth", false), uniform(2, false)];
            label = "GX copy bindings";
        } else {
            entries = [uniform(0, true)];
            for (let map = 0; map < 8; map++) entries.push(texture(1 + map, "float", false), sampler(9 + map), sampler(25 + map));
            label = "GX bindings";
        }
        const bindGroupLayout = gpu.device.createBindGroupLayout({ label, entries });
        const layout = gpu.device.createPipelineLayout({ label, bindGroupLayouts: [bindGroupLayout] });
        made = { bindGroupLayout, layout };
        objects.layouts[slot] = made;
        return made;
    }

    function streamText(words, at, end) {
        if (at >= end) throw new StreamError("missing stream text length");
        const length = words[at];
        const next = at + 1 + Math.ceil(length / 4);
        if (next > end) throw new StreamError("stream text past the end of its record");
        const start = (words.byteOffset >>> 0) + (at + 1) * 4;
        return [decodeString(start, length), next];
    }

    // A pipeline record: index, token, kind, multisampled source, shader, format, write
    // mask, samples, has depth, compare, write, blend enabled, blend (colour op, src, dst,
    // alpha op, src, dst), has vertex buffer, stride, attribute count and attributes
    // (format, offset, location), constant count and constants (f64, name), then the vertex
    // and fragment entry names.
    function decodePipeline(words, at, end, f64) {
        if (end - at < 21) throw new StreamError("truncated pipeline descriptor");
        const index = words[at];
        const token = words[at + 1];
        const kind = words[at + 2];
        if (kind > 3) throw new TypeError(`unknown pipeline kind ${kind}`);
        const multisampled = words[at + 3] !== 0;
        const module = objectAt(objects.shaders, words[at + 4], "shader");
        const target = { format: pick(FORMATS, words[at + 5], "format"), writeMask: words[at + 6] };
        const samples = words[at + 7];
        const hasDepth = words[at + 8] !== 0;
        const compare = words[at + 9];
        const write = words[at + 10] !== 0;
        if (words[at + 11] !== 0) {
            target.blend = {
                color: {
                    srcFactor: pick(BLEND_FACTORS, words[at + 13], "blend factor"),
                    dstFactor: pick(BLEND_FACTORS, words[at + 14], "blend factor"),
                    operation: pick(BLEND_OPERATIONS, words[at + 12], "blend operation"),
                },
                alpha: {
                    srcFactor: pick(BLEND_FACTORS, words[at + 16], "blend factor"),
                    dstFactor: pick(BLEND_FACTORS, words[at + 17], "blend factor"),
                    operation: pick(BLEND_OPERATIONS, words[at + 15], "blend operation"),
                },
            };
        }
        const hasVertex = words[at + 18] !== 0;
        const stride = words[at + 19];
        const attributeCount = words[at + 20];
        let p = at + 21;
        if (p + attributeCount * 3 >= end) throw new StreamError("truncated pipeline attributes or constant count");
        const attributes = [];
        for (let i = 0; i < attributeCount; i++, p += 3) {
            attributes.push({ format: pick(VERTEX_FORMATS, words[p], "vertex format"), offset: words[p + 1], shaderLocation: words[p + 2] });
        }
        const constantCount = words[p++];
        let constants;
        for (let i = 0; i < constantCount; i++) {
            if (p + 2 >= end) throw new StreamError("truncated pipeline constant");
            const value = f64(p);
            let name;
            [name, p] = streamText(words, p + 2, end);
            constants ??= {};
            constants[name] = value;
        }
        let vertexEntry, fragmentEntry;
        [vertexEntry, p] = streamText(words, p, end);
        [fragmentEntry, p] = streamText(words, p, end);
        if (p !== end) throw new StreamError("trailing pipeline operands");
        const fixed = kind === 3 ? null : kindLayouts(kind, multisampled);
        const desc = {
            label: kind === 0 ? "GX pipeline" : "GX blit pipeline",
            layout: fixed ? fixed.layout : "auto",
            vertex: {
                module,
                entryPoint: vertexEntry,
                buffers: hasVertex ? [{ arrayStride: stride, stepMode: "vertex", attributes }] : [],
            },
            fragment: { module, entryPoint: fragmentEntry, targets: [target] },
            primitive: { topology: "triangle-list", frontFace: "ccw", cullMode: "none" },
            multisample: { count: samples, mask: 0xffffffff, alphaToCoverageEnabled: false },
        };
        if (constants) desc.fragment.constants = constants;
        if (hasDepth) {
            desc.depthStencil = {
                format: "depth32float",
                depthWriteEnabled: write,
                depthCompare: pick(COMPARE_FUNCTIONS, compare, "compare"),
            };
        }
        return { index, token, desc, fixed };
    }

    function beginEncoder() {
        if (pass !== null) throw new StreamError("copy inside a render pass");
        commandEncoder ??= gpu.device.createCommandEncoder();
    }

    function inPass() {
        if (pass === null) throw new StreamError("draw state outside a render pass");
        return pass;
    }

    // The group, offset and layout bound in the open pass. A group stays bound across
    // pipelines of one layout, so setting it again is skipped: the stream sets it per draw
    // and per split triangle, and each call is a message to Chrome's GPU process, which also
    // runs the compositor.
    let boundGroup = null;
    let boundHasOffset = 0;
    let boundOffset = 0;
    let boundLayout = null;

    function forgetBound() {
        boundGroup = null;
        boundLayout = null;
    }

    function setPipeline(entry) {
        inPass().setPipeline(entry.pipeline);
        if (entry.layout !== boundLayout) {
            boundLayout = entry.layout;
            boundGroup = null;
        }
    }

    // Bind groups by layout and resources, as wgpu's renderer kept them between fields: the
    // stream makes one per bind record, about twice the groups wgpu made, and each is a message
    // to the GPU process. Resources are named by identity, so a destroyed texture or buffer
    // (always replaced by a new object) never matches. Cleared when it grows large.
    const identities = new WeakMap();
    let nextIdentity = 1;
    const groups = new Map();
    const identity = object => {
        let id = identities.get(object);
        if (id === undefined) {
            id = nextIdentity++;
            identities.set(object, id);
        }
        return id;
    };

    function cachedGroup(layout, entries) {
        let key = String(identity(layout));
        for (const { binding, resource } of entries) {
            key += resource.buffer === undefined
                ? `|${binding}:${identity(resource)}`
                : `|${binding}:${identity(resource.buffer)}+${resource.offset}+${resource.size}`;
        }
        let made = groups.get(key);
        if (made === undefined) {
            if (groups.size >= 4096) groups.clear();
            made = gpu.device.createBindGroup({ layout, entries });
            groups.set(key, made);
        }
        return made;
    }

    function setGroup(hasOffset, offset) {
        if (group === null) throw new StreamError("set group with no group made");
        if (hasOffset) offset += groupUniformBase;
        if (group === boundGroup && hasOffset === boundHasOffset && offset === boundOffset) return;
        streamOffsets[0] = offset;
        inPass().setBindGroup(0, group, streamOffsets, 0, hasOffset);
        boundGroup = group;
        boundHasOffset = hasOffset;
        boundOffset = offset;
    }

    // Runs a packed stream of `count` words at `pointer`. Returns 0, or a failure whose
    // reason is in lastFailure; validation errors land in the open error scope instead.
    function run(pointer, count) {
        try {
            refresh();
            pointer >>>= 0;
            const words = new Uint32Array(memory.buffer, pointer, count);
            const f32 = index => view.getFloat32(pointer + index * 4, true);
            const f64 = index => view.getFloat64(pointer + index * 4, true);
            let at = 0;
            while (at < count) {
                const header = words[at];
                const op = header & 0xff;
                const operands = header >>> 8;
                const w = at + 1;
                at = w + operands;
                if (at > count) throw new StreamError("stream record past the end");
                const expected = streamOperandCounts[op];
                if (expected >= 0 && operands !== expected) throw new StreamError(`wrong operand count for opcode ${op}`);
                switch (op) {
                case 1: // texture
                    objects.textures[words[w]] = {
                        texture: gpu.device.createTexture({
                            label: "gfx texture",
                            size: { width: words[w + 1], height: words[w + 2], depthOrArrayLayers: 1 },
                            mipLevelCount: words[w + 3],
                            sampleCount: words[w + 4],
                            format: pick(FORMATS, words[w + 5], "format"),
                            usage: words[w + 6],
                            dimension: "2d",
                            viewFormats: [],
                        }),
                        views: new Map(),
                    };
                    break;
                case 2: // destroy texture
                    submitHeld();
                    objectAt(objects.textures, words[w], "texture").texture.destroy();
                    break;
                case 3: // drop texture
                    objectAt(objects.textures, words[w], "texture");
                    objects.textures[words[w]] = undefined;
                    break;
                case 4: // surface
                    heldSurface = true;
                    objects.textures[words[w]] = { texture: gpu.context.getCurrentTexture(), views: new Map() };
                    break;
                case 5: // sampler
                    objects.samplers[words[w]] = gpu.device.createSampler({
                        addressModeU: pick(ADDRESS_MODES, words[w + 1], "address mode"),
                        addressModeV: pick(ADDRESS_MODES, words[w + 2], "address mode"),
                        addressModeW: "clamp-to-edge",
                        magFilter: pick(FILTER_MODES, words[w + 3], "filter"),
                        minFilter: pick(FILTER_MODES, words[w + 4], "filter"),
                        mipmapFilter: pick(MIPMAP_FILTER_MODES, words[w + 5], "mipmap filter"),
                        lodMinClamp: f32(w + 6),
                        lodMaxClamp: f32(w + 7),
                        maxAnisotropy: words[w + 8] || 1,
                    });
                    break;
                case 6: // drop sampler
                    objectAt(objects.samplers, words[w], "sampler");
                    objects.samplers[words[w]] = undefined;
                    break;
                case 7: { // shader
                    const [code, next] = streamText(words, w + 1, at);
                    if (next !== at) throw new StreamError("trailing shader operands");
                    objects.shaders[words[w]] = gpu.device.createShaderModule({ label: "GX shader", code });
                    break;
                }
                case 8: // drop shader
                    objectAt(objects.shaders, words[w], "shader");
                    objects.shaders[words[w]] = undefined;
                    break;
                case 9: { // pipeline
                    const { index, token, desc, fixed } = decodePipeline(words, w, at, f64);
                    const store = pipeline => {
                        objects.pipelines[index] = {
                            pipeline,
                            layout: fixed ? fixed.bindGroupLayout : pipeline.getBindGroupLayout(0),
                        };
                    };
                    if (token === 0) {
                        store(gpu.device.createRenderPipeline(desc));
                    } else {
                        gpu.device.createRenderPipelineAsync(desc).then(pipeline => {
                            try {
                                store(pipeline);
                            } catch (error) {
                                console.error("webgpu pipeline settle:", error);
                                settle(token, -1, 0);
                                return;
                            }
                            settle(token, 0, 0);
                        }, error => {
                            console.warn("webgpu createRenderPipelineAsync rejected:", error);
                            settle(token, -1, 0);
                        });
                    }
                    break;
                }
                case 10: // drop pipeline
                    objectAt(objects.pipelines, words[w], "pipeline");
                    objects.pipelines[words[w]] = undefined;
                    break;
                case 11: // read slot
                    objects.slots[words[w]] = gpu.device.createBuffer({
                        label: "GX read-back",
                        size: words[w + 1],
                        usage: MAP_READ | COPY_DST,
                    });
                    break;
                case 12: // drop read slot
                    submitHeld();
                    objectAt(objects.slots, words[w], "read slot").destroy();
                    objects.slots[words[w]] = undefined;
                    break;
                case 13: // push scope
                    submitHeld();
                    gpu.device.pushErrorScope(pick(ERROR_FILTERS, words[w], "error filter"));
                    break;
                case 14: // pop scope
                    if (popErrorScope(words[w], words[w + 1], words[w + 2]) < 0) throw new Error("popErrorScope failed");
                    break;
                case 15: // work done
                    if (onSubmittedWorkDone(words[w]) < 0) throw new Error("onSubmittedWorkDone failed");
                    break;
                case 16: { // write ring
                    const size = words[w + 3];
                    const buffer = ensureRing(words[w], words[w + 1], size);
                    if (size !== 0) gpu.queue.writeBuffer(buffer, 0, memory.buffer, words[w + 2], size);
                    break;
                }
                case 17: { // write texture
                    submitHeld();
                    const width = words[w + 4];
                    const height = words[w + 5];
                    const bytesPerRow = words[w + 7];
                    gpu.queue.writeTexture(
                        {
                            texture: objectAt(objects.textures, words[w], "texture").texture,
                            mipLevel: words[w + 1],
                            origin: { x: words[w + 2], y: words[w + 3], z: 0 },
                        },
                        new Uint8Array(memory.buffer, words[w + 6], words[w + 8]),
                        { offset: 0, bytesPerRow, rowsPerImage: height },
                        { width, height, depthOrArrayLayers: 1 },
                    );
                    break;
                }
                case 18: { // begin pass
                    beginEncoder();
                    const colourView = textureView(objectAt(objects.textures, words[w], "texture"), words[w + 1], 1);
                    const depthIndex = words[w + 2];
                    const colourClear = words[w + 3] !== 0;
                    const depthClear = words[w + 4] !== 0;
                    if (colourClear) {
                        colorClearAttachment.view = colourView;
                        clearColor.r = f64(w + 5);
                        clearColor.g = f64(w + 7);
                        clearColor.b = f64(w + 9);
                        clearColor.a = f64(w + 11);
                    } else {
                        colorLoadAttachment.view = colourView;
                    }
                    const hasDepth = depthIndex !== 0;
                    if (hasDepth) {
                        const depthView = textureView(objectAt(objects.textures, depthIndex, "texture"), 0, 0);
                        if (depthClear) {
                            depthClearAttachment.view = depthView;
                            depthClearAttachment.depthClearValue = f32(w + 13);
                        } else {
                            depthLoadAttachment.view = depthView;
                        }
                    }
                    const index = ((colourClear ? 1 : 0) << 2) | ((hasDepth ? 1 : 0) << 1) | ((hasDepth && depthClear) ? 1 : 0);
                    pass = commandEncoder.beginRenderPass(passDescriptors[index]);
                    forgetBound();
                    break;
                }
                case 19: // end pass
                    inPass().end();
                    pass = null;
                    break;
                case 20: // set pipeline
                    setPipeline(objectAt(objects.pipelines, words[w], "pipeline"));
                    break;
                case 21: { // bind
                    if (operands < 2 || operands !== 2 + words[w + 1] * 5) throw new StreamError("wrong bind operand count");
                    const layout = objectAt(objects.pipelines, words[w], "pipeline").layout;
                    const entries = [];
                    let uniformBase = 0;
                    for (let i = 0, e = w + 2; i < words[w + 1]; i++, e += 5) {
                        const binding = words[e];
                        const kind = words[e + 1];
                        let resource;
                        if (kind === 0) {
                            resource = textureView(objectAt(objects.textures, words[e + 2], "texture"), words[e + 3], words[e + 4]);
                        } else if (kind === 1) {
                            resource = objectAt(objects.samplers, words[e + 2], "sampler");
                        } else if (kind === 2) {
                            const chunk = ringEntry(2, words[e + 2]);
                            uniformBase = chunk.base;
                            resource = { buffer: chunk.current, offset: 0, size: words[e + 4] };
                        } else if (kind === 3) {
                            const params = ringEntry(3, 0);
                            resource = { buffer: params.current, offset: params.base + words[e + 3], size: words[e + 4] };
                        } else {
                            throw new TypeError(`unknown binding kind ${kind}`);
                        }
                        entries.push({ binding, resource });
                    }
                    group = cachedGroup(layout, entries);
                    groupUniformBase = uniformBase;
                    break;
                }
                case 22: // set group
                    setGroup(words[w], words[w + 1]);
                    break;
                case 23: { // vertex buffer
                    const chunk = ringEntry(0, words[w]);
                    const size = words[w + 2];
                    if (size === 0) inPass().setVertexBuffer(0, chunk.current, chunk.base + words[w + 1]);
                    else inPass().setVertexBuffer(0, chunk.current, chunk.base + words[w + 1], size);
                    break;
                }
                case 24: { // index buffer
                    const chunk = ringEntry(1, words[w]);
                    const size = words[w + 2];
                    if (size === 0) inPass().setIndexBuffer(chunk.current, "uint32", chunk.base + words[w + 1]);
                    else inPass().setIndexBuffer(chunk.current, "uint32", chunk.base + words[w + 1], size);
                    break;
                }
                case 25: // scissor
                    inPass().setScissorRect(words[w], words[w + 1], words[w + 2], words[w + 3]);
                    break;
                case 26: // viewport
                    inPass().setViewport(f32(w), f32(w + 1), f32(w + 2), f32(w + 3), f32(w + 4), f32(w + 5));
                    break;
                case 27: // draw
                    inPass().draw(words[w], 1, words[w + 1], 0);
                    break;
                case 28: // draw indexed
                    inPass().drawIndexed(words[w], 1, words[w + 1], 0, 0);
                    break;
                case 29: { // draw split: each triangle with each pipeline in turn
                    if (operands < 7 || operands !== 7 + words[w + 6]) throw new StreamError("wrong split draw operand count");
                    const first = words[w];
                    const triangles = Math.floor(words[w + 1] / 3);
                    const indexed = words[w + 2] !== 0;
                    const hasGroup = words[w + 3] !== 0;
                    const hasOffset = words[w + 4];
                    const offset = words[w + 5];
                    const passes = [];
                    for (let i = 0; i < words[w + 6]; i++) passes.push(objectAt(objects.pipelines, words[w + 7 + i], "pipeline"));
                    const target = inPass();
                    for (let t = 0; t < triangles; t++) {
                        const start = first + t * 3;
                        for (const pipeline of passes) {
                            setPipeline(pipeline);
                            if (hasGroup) setGroup(hasOffset, offset);
                            if (indexed) target.drawIndexed(3, 1, start, 0, 0);
                            else target.draw(3, 1, start, 0);
                        }
                    }
                    break;
                }
                case 30: // copy texture
                    beginEncoder();
                    copyTextureSource.texture = objectAt(objects.textures, words[w], "texture").texture;
                    copyTextureSource.mipLevel = words[w + 1];
                    copyTextureDestination.texture = objectAt(objects.textures, words[w + 2], "texture").texture;
                    copyTextureDestination.mipLevel = words[w + 3];
                    copyExtent.width = words[w + 4];
                    copyExtent.height = words[w + 5];
                    commandEncoder.copyTextureToTexture(copyTextureSource, copyTextureDestination, copyExtent);
                    break;
                case 31: { // read
                    beginEncoder();
                    const x = words[w + 3];
                    const y = words[w + 4];
                    copyTextureToBufferSource.texture = objectAt(objects.textures, words[w], "texture").texture;
                    copyTextureToBufferSource.mipLevel = words[w + 1];
                    copyTextureToBufferSource.aspect = words[w + 2] === 1 ? "depth-only" : "all";
                    copyTextureToBufferSource.origin = x === 0 && y === 0 ? origin3d : { x, y, z: 0 };
                    copyTextureToBufferDestination.buffer = objectAt(objects.slots, words[w + 5], "read slot");
                    copyTextureToBufferDestination.offset = words[w + 6];
                    copyTextureToBufferDestination.bytesPerRow = words[w + 7];
                    copyTextureToBufferDestination.rowsPerImage = words[w + 9];
                    copyExtent.width = words[w + 8];
                    copyExtent.height = words[w + 9];
                    commandEncoder.copyTextureToBuffer(copyTextureToBufferSource, copyTextureToBufferDestination, copyExtent);
                    break;
                }
                case 32: // submit
                    if (pass !== null) throw new StreamError("submit inside a render pass");
                    if (commandEncoder !== null) {
                        held.push(commandEncoder.finish());
                        commandEncoder = null;
                    }
                    if (heldSurface) {
                        submitHeld();
                    } else if (!submitQueued && held.length !== 0) {
                        submitQueued = true;
                        queueMicrotask(submitAtTaskEnd);
                    }
                    break;
                case 33: // map read
                    if (mapInto(objectAt(objects.slots, words[w], "read slot"), 0, words[w + 1], words[w + 2], words[w + 3]) < 0) {
                        throw new Error("mapRead failed");
                    }
                    break;
                case 34: { // write list buffer: pointer, size, count, then (ring, chunk, base) each
                    if (operands < 3 || operands !== 3 + words[w + 2] * 3) throw new StreamError("wrong list buffer operand count");
                    const size = words[w + 1];
                    const buffer = ensureRing(LIST_BUFFER_RING, 0, size);
                    if (size !== 0) gpu.queue.writeBuffer(buffer, 0, memory.buffer, words[w], size);
                    for (let i = 0, p = w + 3; i < words[w + 2]; i++, p += 3) {
                        placeChunk(words[p], words[p + 1], buffer, words[p + 2]);
                    }
                    break;
                }
                default:
                    throw new StreamError(`unknown stream opcode ${op}`);
                }
            }
            if (pass !== null) throw new StreamError("unterminated render pass");
            return 0;
        } catch (error) {
            if (pass !== null) {
                try { pass.end(); } catch {}
            }
            pass = null;
            commandEncoder = null;
            group = null;
            return failure("run", error, -1);
        } finally {
            applyReleases();
        }
    }

    const clearColor = { r: 0, g: 0, b: 0, a: 0 };
    const colorClearAttachment = {
        view: null,
        loadOp: "clear",
        storeOp: "store",
        clearValue: clearColor,
    };
    const colorLoadAttachment = { view: null, loadOp: "load", storeOp: "store" };
    const colorClearAttachments = [colorClearAttachment];
    const colorLoadAttachments = [colorLoadAttachment];
    const depthClearAttachment = {
        view: null,
        depthLoadOp: "clear",
        depthStoreOp: "store",
        depthClearValue: 0,
    };
    const depthLoadAttachment = { view: null, depthLoadOp: "load", depthStoreOp: "store" };
    const passDescriptors = [];
    for (let colorClear = 0; colorClear < 2; colorClear++) {
        for (let hasDepth = 0; hasDepth < 2; hasDepth++) {
            for (let depthClear = 0; depthClear < 2; depthClear++) {
                const descriptor = {
                    colorAttachments: colorClear ? colorClearAttachments : colorLoadAttachments,
                };
                if (hasDepth) {
                    descriptor.depthStencilAttachment = depthClear ? depthClearAttachment : depthLoadAttachment;
                }
                passDescriptors[(colorClear << 2) | (hasDepth << 1) | depthClear] = descriptor;
            }
        }
    }
    const bindGroupOffsets = new Uint32Array(1);
    const origin3d = { x: 0, y: 0, z: 0 };
    const copyExtent = { width: 0, height: 0, depthOrArrayLayers: 1 };
    const copyTextureSource = { texture: null, mipLevel: 0, origin: origin3d };
    const copyTextureDestination = { texture: null, mipLevel: 0, origin: origin3d };
    const copyTextureToBufferSource = { texture: null, mipLevel: 0, origin: origin3d, aspect: "all" };
    const copyTextureToBufferDestination = { buffer: null, offset: 0, bytesPerRow: 0, rowsPerImage: 0 };

    return {
        webgpu: {
            limit,
            release,
            destroyBuffer,
            destroyTexture,
            createBuffer,
            createBufferInit,
            createTexture,
            createTextureView,
            createSampler,
            writeBuffer,
            writeTexture,
            createBindGroupLayout,
            createBindGroup,
            createPipelineLayout,
            createShaderModule,
            createRenderPipeline,
            createRenderPipelineAsync,
            getBindGroupLayout,
            finishEncoder,
            submit,
            mapRead,
            pushErrorScope,
            popErrorScope,
            onSubmittedWorkDone,
            canvasFormat,
            canvasTexture,
            handleCount,
            lastFailure,
            failureText,
            run,
        },
    };
}
