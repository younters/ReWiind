// Stands in for web/machine.mjs under the machine worker: a guest that only records what the
// worker asks of it. `globalThis.fakeMachine` steers it and `install` puts it in place.
import { register } from "node:module";

export const encoder = new TextEncoder();
export class DiscError extends Error {}

export async function instantiate(module, source, options, host) {
    const fake = globalThis.fakeMachine;
    let cycles = 0, stopped = false;
    fake.stops.push(() => { stopped = true; });
    const machine = {
        step: () => { cycles += 1000; return !stopped; },
        complete: async code => { fake.completed?.push([machine, code]); },
        wanted: () => fake.wanted?.splice(0) ?? [],
        bring: packs => { fake.brought?.push([machine, packs.map(pack => pack.regions), cycles]); },
        finish() {}, save() { if (fake.card) host.send(6, fake.card); }, report() {}, record() {},
        saveState: () => host.send(15, fake.state()),
        saveStateNow: () => host.send(15, fake.state()),
        loadState(bytes) {
            if (fake.refuse) throw new Error("refused");
            fake.loaded.push(bytes.slice());
        },
        displayAspect() {}, calibrate() {}, observe() {}, memoryBytes: () => 0, warms: () => !!fake.warms,
        metric: index => [cycles, 0, 0, fake.fields ?? 0, 1000, Number(!!fake.fields)][index] ?? 0,
        realRemote: () => 0, realPoll() {},
    };
    fake.machines?.push(machine);
    return machine;
}

export function install() {
    const hook = `export function resolve(specifier, context, next) {
        if (specifier === "./machine.mjs" && context.parentURL?.includes("/machine-worker.mjs"))
            return { url: ${JSON.stringify(import.meta.url)}, shortCircuit: true };
        return next(specifier, context);
    }`;
    register(`data:text/javascript,${encodeURIComponent(hook)}`);
}
