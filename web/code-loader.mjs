// Gets the second file of a Play build (docs/web.md), which has all code, while the game runs with the first.

const PAIR = "rewiind.pair";
const mark = module => {
    const [own] = WebAssembly.Module.customSections(module, PAIR);
    return own && new Uint8Array(own).join();
};

/** Whether the two modules come from the same build. Only then can one go on in the memory of the other. */
export function samePair(first, code) {
    const own = mark(first);
    return own !== undefined && own === mark(code);
}

// A download may take this long, and as much longer as its bytes need on a slow connection of 1 Mbit/s.
const LIMITS = { retry: 3000, wait: 60_000, bytesPerMs: 125 };

/** `spawn` gives a worker of code-worker.mjs. */
export class CodeLoader {
    /** The module, once it is here. */
    module = undefined;
    #spawn;
    #limits;
    #loading;
    #cancel;
    #fresh = false;

    constructor(spawn, limits = LIMITS) {
        this.#spawn = spawn;
        this.#limits = limits;
    }

    /** The module at `url` that belongs to `first`. All who ask meanwhile wait for the same one. A failure is not kept. */
    get(url, first) {
        if (this.module && samePair(first, this.module)) return Promise.resolve(this.module);
        this.module = undefined;
        this.#loading ??= this.#load(url, first).finally(() => { this.#loading = this.#cancel = undefined; });
        return this.#loading;
    }

    /** The module turned out to be of no use. The next time it comes from the server again. */
    drop() {
        this.module = undefined;
        this.#fresh = true;
    }

    /** Nobody wants it any more. */
    cancel() { this.#cancel?.(Object.assign(new Error("The download was cancelled."), { cancelled: true })); }

    async #load(url, first) {
        try {
            this.module = await this.#attempt(url, first, this.#fresh);
        } catch (error) {
            if (error.cancelled) throw error;
            await new Promise((resolve, reject) => {
                const timer = setTimeout(resolve, this.#limits.retry);
                this.#cancel = why => { clearTimeout(timer); reject(why); };
            });
            this.module = await this.#attempt(url, first, true);
        }
        this.#fresh = false;
        return this.module;
    }

    #attempt(url, first, fresh) {
        let worker, timer;
        return new Promise((resolve, reject) => {
            const limit = ms => {
                clearTimeout(timer);
                timer = setTimeout(() => reject(new Error("The download stopped.")), ms);
            };
            this.#cancel = reject;
            limit(this.#limits.wait);
            worker = this.#spawn();
            worker.onmessage = ({ data }) => {
                if (data.size !== undefined) limit(this.#limits.wait + data.size / this.#limits.bytesPerMs);
                else if (!data.module) reject(new Error(data.message));
                else if (samePair(first, data.module)) resolve(data.module);
                else reject(Object.assign(new Error("The game was built again in the meantime."), { otherBuild: true }));
            };
            worker.onmessageerror = () => reject(new Error("The browser could not hand it over."));
            worker.onerror = event => {
                event.preventDefault?.();
                reject(new Error(event.message || "Its worker did not start."));
            };
            worker.postMessage({ url, fresh });
        }).finally(() => {
            clearTimeout(timer);
            worker?.terminate();
        });
    }
}
