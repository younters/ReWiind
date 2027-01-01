// The phones of one room, without anything of Cloudflare's, so that tests can run it.
export const MAX_PHONES = 4;

export const isSecret = text => typeof text === "string" && /^[A-Za-z0-9_-]{22,64}$/.test(text);

/** Whether two secrets are the same, in a time that says nothing about where they differ. */
export function same(kept, given) {
    if (typeof given !== "string" || typeof kept !== "string" || given.length !== kept.length) return false;
    let differs = 0;
    for (let i = 0; i < kept.length; i++) differs |= kept.charCodeAt(i) ^ given.charCodeAt(i);
    return differs === 0;
}

export class Peers {
    /** `list` has `{ id, token, name, gone }`, where `gone` is when the phone's connection ended. */
    constructor(list = []) { this.list = list; }

    /** Lets a phone in, or in again with its token. Undefined when the room is full. */
    enter(id, token, name, unique) {
        let known = this.list.find(own => own.id === id && same(own.token, token));
        const fresh = !known;
        if (!known) {
            if (this.list.length >= MAX_PHONES) {
                // A phone that left makes room for one that is here.
                const away = this.list.filter(own => own.gone).sort((a, b) => a.gone - b.gone)[0];
                if (!away) return undefined;
                this.list = this.list.filter(own => own !== away);
            }
            known = { id: unique(), token: unique(), name };
            this.list.push(known);
        }
        known.gone = undefined;
        known.name = name;
        return { known, fresh };
    }

    leave(id, now) {
        const known = this.list.find(own => own.id === id);
        if (known) known.gone = now;
    }

    /** Drops the phones that left before `then`, and gives their ids. */
    forget(then) {
        const lost = this.list.filter(own => own.gone && own.gone <= then).map(own => own.id);
        this.list = this.list.filter(own => !lost.includes(own.id));
        return lost;
    }

    anyGone() { return this.list.some(own => own.gone); }
    present() { return this.list.filter(own => !own.gone).map(({ id, name }) => ({ id, name })); }
}
