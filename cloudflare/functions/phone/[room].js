// Takes the WebSocket of a game page or a phone to its room. The secrets come later, in the first message, so no
// address or log has them.
export async function onRequestGet({ request, env, params }) {
    if (!/^[A-Za-z0-9_-]{22}$/.test(params.room)) return new Response("Unknown room.", { status: 404 });
    if (request.headers.get("Upgrade") !== "websocket") return new Response("Expected a WebSocket.", { status: 426 });
    if (request.headers.get("Origin") !== new URL(request.url).origin) return new Response("Another site's page.", { status: 403 });
    return env.ROOMS.get(env.ROOMS.idFromName(params.room)).fetch(request);
}
