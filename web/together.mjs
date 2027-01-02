// "Play together" on a game's page (docs/install.md): the session's room and connections (together-link.mjs), and what
// the players see of it. The machine worker has the session itself. This page only passes its packets on.
import { allocateHidRing, hidRing, HID_REPORT } from "./hid-ring.mjs";
import { rooms } from "./phone-link.mjs";
import { WAKE } from "./shared.mjs";
import { hostSession, joinSession, sessionCode, sessionKey, sessionText, splitPackets } from "./together-link.mjs";

// The host's saves come in bursts of some hundred packets.
const RING_BYTES = 512 * 1024;
const NO_RELAY = "The connection to the other player was lost. Your networks may allow no direct way, and the free relay may have reached its limit for today.";

/** What the page's address asks for: `host`, a code, or nothing. */
export function togetherWish(search = location.search) {
    const asked = new URLSearchParams(search).get("together");
    return asked === "host" ? { host: true } : asked && { host: false, code: sessionCode(asked) };
}

function element(tag, properties = {}, ...children) {
    const node = Object.assign(document.createElement(tag), properties);
    node.append(...children);
    return node;
}

/**
 * `wish` is from `togetherWish`, `game` the game's number and `mount` the element over which the panel goes. `hasCard` says
 * that the saves are on a memory card. `tell` posts to the machine worker, and `leave` goes back to the library.
 */
export function playTogether({ wish, game, hasCard, mount, control, tell, leave }) {
    const buffer = allocateHidRing(RING_BYTES);
    const ring = hidRing(buffer);
    let session, view = {}, over = false, begun = false;
    const line = element("p", { className: "together-line" }), people = element("ul");
    line.setAttribute("role", "status");
    const body = element("div"), actions = element("div", { className: "controls" });
    const panel = element("section", { id: "together" }, element("h2", {}, wish.host ? "Play together" : "Join a game"), body, line, people, actions);
    const late = element("p", { id: "together-late", hidden: true });
    late.setAttribute("role", "status");
    mount.append(panel, late);
    const button = (label, onclick, primary = false) => element("button", { type: "button", textContent: label, onclick, className: primary ? "primary" : "" });
    const cancel = button("Cancel", () => { finish(); leave(); });
    actions.append(cancel);

    const receive = (peer, bytes) => {
        if (!ring.write(HID_REPORT, peer, bytes)) return;
        Atomics.add(control, WAKE, 1);
        Atomics.notify(control, WAKE);
    };
    const lost = peer => tell({ type: "together", op: "lose", peer });
    const failed = error => { if (!over) ended({ reason: error.status === 503 ? NO_RELAY : error.message }); };
    const links = { receive, lost, failed, changed: show };

    function finish() {
        over = true;
        session?.close();
    }

    function show() {
        if (over) return;
        const ways = new Map(session?.peers().map(({ number, via }) => [number, via]));
        const way = via => ({ direct: "direct connection", relay: "through the relay, which is slower", connecting: "connecting…" })[via] ?? "";
        if (wish.host) {
            const guests = view.guests ?? [];
            people.replaceChildren(...[...ways].map(([number, via], index) => {
                const guest = guests.find(own => own.peer === number);
                const how = [way(via), guest?.trip !== undefined && `${guest.trip} ms`, guest && !guest.ready && "getting your save"].filter(Boolean);
                return element("li", {}, `Player ${index + 2}: ${how.join(", ")}`);
            }));
            start.disabled = !view.can_start;
            line.textContent = !session ? "Opening the session…" : !ways.size ? "Waiting for others to join."
                : view.can_start ? `Ready. Your controls will answer ${Math.round(view.delay * 1000 / 60)} ms later than when you play alone.` : "Getting the others ready…";
        } else line.textContent = !session ? "Joining…" : view.stage === 1 ? `Getting the host's save: ${view.percent ?? 0}%`
            : view.stage === 2 ? "Waiting for the host to begin." : `Connecting to the host (${way(ways.get(0))})`;
        const missing = begun ? (view.late ?? []).map(player => player + 1) : [];
        late.hidden = !missing.length;
        late.textContent = missing.length ? `Waiting for player ${missing.join(" and ")}…` : "";
    }

    const start = button("Start game", () => { start.disabled = true; tell({ type: "together", op: "begin" }); }, true);
    start.disabled = true;

    async function open() {
        if (!rooms) throw new Error("This site has no service through which players can meet.");
        const { hostRoom, joinRoom, ICE_SERVERS } = await rooms();
        let code = wish.code;
        if (wish.host) {
            let link = "";
            session = await hostSession({ ...links, hostRoom: () => hostRoom(undefined, (room, join) => link = `/#${sessionText({ room, join }, game)}`) });
            code = session.code;
            const address = element("input", { readOnly: true, value: new URL(link, location.href).href, onfocus: () => address.select() });
            address.setAttribute("aria-label", "Link for the other players");
            const copy = button("Copy link", async () => {
                try { await navigator.clipboard.writeText(address.value); copy.textContent = "Copied"; } catch { address.select(); }
            });
            body.append(
                element("p", {}, "Send this link to up to three others. Each needs their own copy of the same game."),
                element("div", { className: "controls" }, address, copy),
                element("p", { className: "phone-note" }, `${hasCard ? "They get your whole memory card, with the saves of all games on it." : "They play from your save, which goes to them with the names of your Miis."} Players can see each other's internet address.`));
            actions.prepend(start);
        } else {
            if (!code) throw new Error("This link is incomplete. Ask for it again.");
            body.append(element("p", {}, "You'll play from the host's save. Your own save stays as it is. Players can see each other's internet address."));
            session = await joinSession({ ...links, joinRoom, iceServers: ICE_SERVERS, code });
        }
        show();
        return { host: !!wish.host, key: await sessionKey(code.join) };
    }

    /** The session is over. The host says whether the progress stays. */
    function ended({ reason, progress }) {
        if (over && !progress) return leave();
        finish();
        late.hidden = true;
        if (!reason && !progress) return leave();
        panel.hidden = false;
        body.replaceChildren(element("p", {}, reason || "You left the game."));
        line.textContent = progress ? "Keep the progress of this game in your save?" : "";
        people.replaceChildren();
        const answer = keep => () => { if (progress) tell({ type: "together-keep", keep }); leave(); };
        actions.replaceChildren(...progress ? [button("Keep", answer(true), true), button("Discard", answer(false))] : [button("OK", answer(false), true)]);
        actions.querySelector("button").focus();
    }

    return {
        buffer, open, ended, failed,
        get playing() { return begun && !over; },
        /** Messages of the machine worker. */
        packets(bytes) { for (const [peer, packet] of splitPackets(bytes)) session?.send(peer, packet); },
        view(next) { view = next; show(); },
        running() { begun = true; panel.hidden = true; show(); },
        leave() { tell({ type: "together", op: "leave" }); },
        close: finish,
    };
}
