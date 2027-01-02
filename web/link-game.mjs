// Adds a game's objects to the ready-made runtime, in the browser and without wasm-ld (docs/web-demo.md).
//
// scripts/web/build-host.py links the runtime alone into `base.wasm`, with nothing between `low` and `high` in its
// memory. A game only adds to that: its functions, types and table entries go behind those of the runtime, and its data
// goes into the gap. So no index in the runtime changes, and its code is copied as it is, but for the functions
// that say where the game's descriptor and tables are. It reads the objects of blood/pkg/wasm_emit/object.blood and no others.

const PAGE_ERROR = "This build of the site is damaged";
const decoder = new TextDecoder();
const HEADER = Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0);
const UNDEFINED = 0x10, LOCAL = 0x02;
// The browsers' limit on the functions of a module.
const MOST_FUNCTIONS = 1_000_000;
// The regions that a file of the game lacks, and what dispatch calls for them (blood/pkg/recompiler/start_file.blood).
const AWAY = "rewiind_play_away", UNBOUND = "rewiind_web_unbound";

class Reader {
    constructor(bytes, at = 0, end = bytes.length) {
        this.bytes = bytes;
        this.at = at;
        this.end = end;
    }
    byte() {
        if (this.at >= this.end) throw new Error(`${PAGE_ERROR}: a module ends early.`);
        return this.bytes[this.at++];
    }
    number() {
        let value = 0;
        for (let scale = 1; ; scale *= 128) {
            const byte = this.byte();
            value += (byte & 127) * scale;
            if (byte < 128) return value;
        }
    }
    signed() {
        let value = 0, shift = 0, byte;
        do {
            byte = this.byte();
            value |= (byte & 127) << shift;
            shift += 7;
        } while (byte >= 128);
        return shift < 32 && byte & 64 ? value | (-1 << shift) : value;
    }
    take(length) {
        if (this.at + length > this.end) throw new Error(`${PAGE_ERROR}: a module ends early.`);
        this.at += length;
        return this.bytes.subarray(this.at - length, this.at);
    }
    name() { return decoder.decode(this.take(this.number())); }
    limits() {
        const flags = this.byte();
        return { flags, least: this.number(), most: flags & 1 ? this.number() : undefined };
    }
}

function number(value) {
    const out = [];
    while (value > 127) {
        out.push((value % 128) | 128);
        value = Math.floor(value / 128);
    }
    out.push(value);
    return out;
}

function signed(value) {
    const out = [];
    while (value > 63 || value < -64) {
        out.push((value & 127) | 128);
        value >>= 7;
    }
    out.push(value & 127);
    return out;
}

const vector = bytes => [...number(bytes.length), ...bytes];
const text = name => vector(new TextEncoder().encode(name));

// Five bytes, as the objects leave for the linker.
function putFixed(bytes, at, value) {
    for (let i = 0; i < 4; i++) bytes[at + i] = ((value >>> (7 * i)) & 127) | 128;
    bytes[at + 4] = (value >>> 28) & 127;
}

// Addresses and table entries are below 2^31, so the signed form is the same.
function putWord(bytes, at, value) {
    for (let i = 0; i < 4; i++) bytes[at + i] = value >>> (8 * i);
}

function sections(bytes) {
    for (let i = 0; i < HEADER.length; i++) if (bytes[i] !== HEADER[i]) throw new Error(`${PAGE_ERROR}: not a WebAssembly module.`);
    const found = [];
    const reader = new Reader(bytes, HEADER.length);
    while (reader.at < reader.end) {
        const id = reader.byte();
        const length = reader.number();
        const start = reader.at;
        reader.take(length);
        const custom = id === 0 ? new Reader(bytes, start, start + length) : undefined;
        found.push({ id, name: custom?.name(), start: custom ? custom.at : start, end: start + length });
    }
    return found;
}

const readerOf = (bytes, section) => new Reader(bytes, section.start, section.end);

function types(reader) {
    return Array.from({ length: reader.number() }, () => {
        const start = reader.at;
        if (reader.byte() !== 0x60) throw new Error(`${PAGE_ERROR}: unknown type.`);
        reader.take(reader.number());
        reader.take(reader.number());
        return reader.bytes.subarray(start, reader.at);
    });
}

/** Imported functions by name, or the number of them all. */
function imports(reader) {
    const functions = [];
    let globals = 0, tables = 0;
    for (let left = reader.number(); left > 0; left--) {
        reader.name();
        const name = reader.name();
        const kind = reader.byte();
        if (kind === 0) functions.push({ name, type: reader.number() });
        else if (kind === 1) { reader.byte(); reader.limits(); tables++; }
        else if (kind === 2) reader.limits();
        else if (kind === 3) { reader.take(2); globals++; }
        else throw new Error(`${PAGE_ERROR}: unknown import.`);
    }
    return { functions, globals, tables };
}

/** What a game needs to know of the runtime. */
function readBase(bytes) {
    const all = new Map(sections(bytes).filter(section => section.id !== 0).map(section => [section.id, section]));
    const base = { bytes, all, globals: 0, exports: new Map(), types: types(readerOf(bytes, all.get(1))), constants: [] };
    base.imported = imports(readerOf(bytes, all.get(2))).functions.length;
    base.defined = readerOf(bytes, all.get(3)).number();

    const table = readerOf(bytes, all.get(4));
    if (table.number() !== 1 || table.byte() !== 0x70) throw new Error(`${PAGE_ERROR}: one table expected.`);
    base.table = table.limits();

    const globals = readerOf(bytes, all.get(6));
    const own = globals.number();
    base.globals = imports(readerOf(bytes, all.get(2))).globals + own;
    for (let left = own; left > 0; left--) {
        globals.take(2);
        const kind = globals.byte();
        // Addresses are 32-bit constants.
        base.constants.push(kind === 0x41 ? globals.signed() : undefined);
        if (kind === 0x42 || kind === 0x23) globals.number();
        else if (kind === 0x43) globals.take(4);
        else if (kind === 0x44) globals.take(8);
        else if (kind === 0xfd) { globals.number(); globals.take(16); }
        if (globals.byte() !== 0x0b) throw new Error(`${PAGE_ERROR}: unknown global.`);
    }

    const exported = readerOf(bytes, all.get(7));
    for (let left = exported.number(); left > 0; left--) {
        const start = exported.at;
        const name = exported.name();
        const kind = exported.byte();
        const index = exported.number();
        base.exports.set(name, { kind, index, entry: bytes.subarray(start, exported.at) });
    }
    return base;
}

/** An object of the game compiler, with its symbols and what is to be filled in. */
function readObject(bytes) {
    const object = { bytes, symbols: [], segments: [], relocations: {}, functions: [] };
    let data, linking;
    for (const section of sections(bytes)) {
        const reader = readerOf(bytes, section);
        if (section.id === 1) object.types = types(reader);
        else if (section.id === 2) object.imports = imports(reader).functions;
        else if (section.id === 3) object.functions = Array.from({ length: reader.number() }, () => reader.number());
        else if (section.id === 10) object.code = section;
        else if (section.id === 11) data = section;
        else if (section.name === "linking") linking = reader;
        else if (section.name === "reloc.CODE") object.relocations.code = reader;
        else if (section.name === "reloc.DATA") object.relocations.data = reader;
    }
    if (data) {
        const reader = readerOf(bytes, data);
        for (let left = reader.number(); left > 0; left--) {
            if (reader.byte() !== 0 || reader.byte() !== 0x41) throw new Error(`${PAGE_ERROR}: unknown data.`);
            reader.signed();
            reader.byte();
            const length = reader.number();
            // Relocations count from the start of the section.
            object.segments.push({ from: reader.at - data.start, length, start: reader.at });
            reader.take(length);
        }
    }
    if (!linking || linking.number() !== 2) throw new Error(`${PAGE_ERROR}: unknown object.`);
    while (linking.at < linking.end) {
        const id = linking.byte();
        const length = linking.number();
        const part = new Reader(bytes, linking.at, linking.at + length);
        linking.take(length);
        if (id === 5) {
            for (let i = 0, count = part.number(); i < count; i++) {
                part.take(part.number());
                object.segments[i].align = 2 ** part.number();
                part.number();
            }
        } else if (id === 8) {
            for (let left = part.number(); left > 0; left--) object.symbols.push(readSymbol(part, object));
        }
    }
    return object;
}

function readSymbol(part, object) {
    const kind = part.byte();
    const flags = part.number();
    const symbol = { kind, flags };
    if (kind === 1) {
        symbol.name = part.name();
        if (flags & UNDEFINED) return symbol;
        symbol.segment = part.number();
        symbol.offset = part.number();
        part.number();
        return symbol;
    }
    symbol.index = part.number();
    if (kind === 0) symbol.name = flags & UNDEFINED ? object.imports[symbol.index].name : part.name();
    return symbol;
}

/**
 * The module of a game, as pieces in order. `low` and `high` are the free part of the runtime's memory (`base.json`).
 * The objects are changed, and `objects` is emptied on the way so that their memory can go.
 */
export function linkGame(baseBytes, { low, high }, objects) {
    const base = readBase(baseBytes);
    const typeOf = new Map(base.types.map((type, index) => [String(type), index]));
    const moreTypes = [];
    const typeIndex = type => {
        const key = String(type);
        let index = typeOf.get(key);
        if (index === undefined) {
            index = base.types.length + moreTypes.length;
            moreTypes.push(type);
            typeOf.set(key, index);
        }
        return index;
    };

    // First the places of everything, then the numbers in the code and data.
    const parts = [];
    const functions = new Map(), addresses = new Map();
    const signatures = [];
    let next = base.imported + base.defined, free = low;
    while (objects.length) {
        const object = readObject(objects.shift());
        object.types = object.types.map(typeIndex);
        object.first = next;
        next += object.functions.length;
        for (const type of object.functions) signatures.push(object.types[type]);
        const most = Math.max(1, ...new Set(object.segments.map(segment => segment.align)));
        object.address = free = Math.ceil(free / most) * most;
        for (const segment of object.segments) {
            segment.address = free = Math.ceil(free / segment.align) * segment.align;
            free += segment.length;
        }
        object.end = free;
        for (const symbol of object.symbols) {
            if (symbol.flags & UNDEFINED) continue;
            if (symbol.kind === 0) symbol.value = object.first + symbol.index - object.imports.length;
            else if (symbol.kind === 1) symbol.value = object.segments[symbol.segment].address + symbol.offset;
            else throw new Error(`${PAGE_ERROR}: unknown symbol.`);
            if (symbol.flags & LOCAL) continue;
            const names = symbol.kind === 0 ? functions : addresses;
            if (names.has(symbol.name)) throw new Error(`The game has two of ${symbol.name}.`);
            names.set(symbol.name, symbol.value);
        }
        parts.push(object);
    }
    if (free > high) throw new Error(`This game's tables need ${Math.ceil((free - low) / 2 ** 20)} MB, more than the ${Math.floor((high - low) / 2 ** 20)} MB that the browser build has for them.`);
    if (next > MOST_FUNCTIONS) throw new Error("This game has more functions than browsers allow.");

    const runtime = (name, kind) => {
        const found = base.exports.get(name);
        if (found?.kind !== kind) throw new Error(`The runtime lacks ${name}.`);
        return found.index;
    };
    const firstEntry = base.table.least;
    const entries = new Map();
    const entry = index => {
        if (!entries.has(index)) entries.set(index, firstEntry + entries.size);
        return entries.get(index);
    };
    const stackPointer = runtime("__stack_pointer", 3);
    const pieces = [], bodies = [], data = [];
    for (const object of parts) {
        for (const symbol of object.symbols) {
            if (!(symbol.flags & UNDEFINED)) continue;
            if (symbol.kind === 0) symbol.value = functions.get(symbol.name) ?? runtime(symbol.name, 0);
            else if (symbol.kind === 1) symbol.value = addresses.get(symbol.name) ?? base.constants[runtime(symbol.name, 3)];
            else symbol.value = symbol.kind === 2 ? stackPointer : 0;
            if (symbol.value === undefined) throw new Error(`The runtime has no address for ${symbol.name}.`);
        }
        const patch = (reader, start) => {
            if (!reader) return;
            reader.number();
            for (let left = reader.number(); left > 0; left--) {
                const kind = reader.byte();
                const at = start + reader.number();
                const index = reader.number();
                const symbol = object.symbols[index]?.value;
                switch (kind) {
                    case 0: case 7: case 20: putFixed(object.bytes, at, symbol); break;
                    case 1: putFixed(object.bytes, at, entry(symbol)); break;
                    case 2: putWord(object.bytes, at, entry(symbol)); break;
                    case 4: putFixed(object.bytes, at, symbol + reader.signed()); break;
                    case 5: putWord(object.bytes, at, symbol + reader.signed()); break;
                    case 6: putFixed(object.bytes, at, object.types[index]); break;
                    default: throw new Error(`${PAGE_ERROR}: unknown relocation ${kind}.`);
                }
            }
        };
        patch(object.relocations.code, object.code?.start);
        if (object.segments.length) {
            patch(object.relocations.data, object.segments[0].start - object.segments[0].from);
            // One segment for each object, since browsers allow only so many.
            const bytes = new Uint8Array(object.end - object.address);
            for (const segment of object.segments) {
                bytes.set(object.bytes.subarray(segment.start, segment.start + segment.length), segment.address - object.address);
            }
            data.push({ address: object.address, bytes });
        }
        if (object.code) {
            const reader = readerOf(object.bytes, object.code);
            if (reader.number() !== object.functions.length) throw new Error(`${PAGE_ERROR}: functions without code.`);
            bodies.push(object.bytes.subarray(reader.at, reader.end));
        }
    }

    // The runtime's functions that name the game's data (blood/pkg/web/page.c).
    const answers = new Map();
    for (const [question, symbol] of [["rewiind_web_game", "rewiind_game"], ["rewiind_web_places", "rewiind_module_places"], ["rewiind_web_away", AWAY]]) {
        const address = addresses.get(symbol);
        if (address === undefined) {
            if (symbol !== "rewiind_module_places") throw new Error(`The game has no ${symbol}.`);
            continue;
        }
        const body = [0, 0x42, ...signed(address), 0x0b];
        answers.set(runtime(question, 0) - base.imported, Uint8Array.from(vector(body)));
    }

    const away = addresses.get(AWAY);
    const section = (id, ...contents) => {
        const length = contents.reduce((sum, piece) => sum + piece.length, 0);
        pieces.push(Uint8Array.of(id, ...number(length)), ...contents.map(piece => piece instanceof Uint8Array ? piece : Uint8Array.from(piece)));
    };
    // A vector of the runtime with more behind it.
    const longer = (id, count, ...more) => {
        const found = base.all.get(id);
        const reader = found && readerOf(baseBytes, found);
        const before = reader?.number() ?? 0;
        section(id, number(before + count), reader ? baseBytes.subarray(reader.at, reader.end) : [], ...more);
    };
    const joined = lists => Uint8Array.from(lists.flat());

    pieces.push(HEADER);
    for (const id of [1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 10, 11]) {
        const found = base.all.get(id);
        if (id === 1) longer(1, moreTypes.length, ...moreTypes);
        else if (id === 3) longer(3, signatures.length, joined(signatures.map(number)));
        else if (id === 4) {
            const { flags, least, most } = base.table;
            section(4, [1, 0x70, flags, ...number(least + entries.size), ...(most === undefined ? [] : number(most + entries.size))]);
        } else if (id === 6) longer(6, 1, [0x7f, 0, 0x41, ...signed(away), 0x0b]);
        else if (id === 7) {
            // Only the linker asked for these.
            const kept = [...base.exports].filter(([name]) => !name.startsWith("pprt_") && !name.startsWith("rewiind_web_")
                && name !== "rewiind_places_word" && name !== "__stack_pointer");
            section(7, number(kept.length + 1), ...kept.map(([, own]) => own.entry), [...text(AWAY), 3, ...number(base.globals)]);
        } else if (id === 9) {
            if (entries.size) longer(9, 1, [0, 0x41, ...signed(firstEntry), 0x0b, ...number(entries.size)], joined([...entries.keys()].map(number)));
            else if (found) longer(9, 0);
        } else if (id === 12) {
            if (found) section(12, number(readerOf(baseBytes, found).number() + data.length));
        } else if (id === 10) {
            const reader = readerOf(baseBytes, found);
            const count = reader.number();
            const own = [];
            let from = reader.at;
            for (let i = 0; i < count; i++) {
                const start = reader.at;
                reader.take(reader.number());
                if (!answers.has(i)) continue;
                own.push(baseBytes.subarray(from, start), answers.get(i));
                from = reader.at;
            }
            own.push(baseBytes.subarray(from, reader.end));
            section(10, number(count + signatures.length), ...own, ...bodies);
        } else if (id === 11) {
            longer(11, data.length, ...data.flatMap(({ address, bytes }) => [[0, 0x41, ...signed(address), 0x0b, ...number(bytes.length)], bytes]));
        } else if (found) section(id, baseBytes.subarray(found.start, found.end));
    }
    // The compiler cuts the module in two by the names of its functions (blood/pkg/recompiler/start_file.blood).
    const names = [...functions, [UNBOUND, runtime(UNBOUND, 0)]].sort((one, other) => one[1] - other[1]);
    const list = [number(names.length), ...names.map(([name, index]) => [...number(index), ...text(name)])];
    const length = list.reduce((sum, piece) => sum + piece.length, 0);
    section(0, text("name"), [1, ...number(length)], joined(list));
    return pieces;
}

/** The pieces as one array. */
export function joinPieces(pieces) {
    const bytes = new Uint8Array(pieces.reduce((sum, piece) => sum + piece.length, 0));
    let at = 0;
    for (const piece of pieces) {
        bytes.set(piece, at);
        at += piece.length;
    }
    return bytes;
}
