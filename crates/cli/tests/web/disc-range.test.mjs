// The served disc's reader (spec 06 section 6.3) against a server that is slow, breaks off or refuses.
//   node --test crates/cli/tests/web/disc-range.test.mjs
import assert from "node:assert/strict";
import { createServer } from "node:http";
import test from "node:test";
import { readDisc } from "../../web/disc-range.mjs";

const image = Uint8Array.from({ length: 4096 }, (_, index) => index * 7);
const patience = { tryMs: 150, totalMs: 900, pauseMs: 20 };

// Reads bytes 100-355 from a server that treats request N as answers[N] says (the last one repeats).
async function read(...answers) {
    let requests = 0;
    const server = createServer((request, response) => {
        const answer = answers[Math.min(requests++, answers.length - 1)];
        const [, first, last] = /^bytes=(\d+)-(\d+)$/.exec(request.headers.range).map(Number);
        const bytes = image.slice(first, last + 1);
        const send = (total = image.length) => {
            response.writeHead(206, {
                "Content-Range": `bytes ${first}-${last}/${total}`, "Content-Length": bytes.length,
            });
            response.end(bytes);
        };
        if (answer === "good") send();
        else if (answer === "other length") send(image.length + 1);
        else if (answer === "reset") request.socket.destroy();
        else if (answer === "half") {
            response.writeHead(206, {
                "Content-Range": `bytes ${first}-${last}/${image.length}`, "Content-Length": bytes.length,
            });
            response.write(bytes.subarray(0, 10), () => request.socket.destroy());
        } else if (typeof answer === "number") response.writeHead(answer).end();
        else assert.equal(answer, "silent");
    });
    await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
    const disc = { url: `http://127.0.0.1:${server.address().port}/`, length: image.length };
    try {
        const bytes = await readDisc(disc, 100, 355, patience);
        assert.deepEqual(bytes, image.slice(100, 356));
        return { requests };
    } catch (error) {
        return { requests, error: error.message };
    } finally {
        server.closeAllConnections();
        server.close();
    }
}

test("a good answer needs one request", async () => {
    assert.deepEqual(await read("good"), { requests: 1 });
});

test("a server that is silent, resets or breaks off is asked again", async () => {
    assert.deepEqual(await read("silent", "good"), { requests: 2 });
    assert.deepEqual(await read("reset", "half", "good"), { requests: 3 });
});

test("a server that never answers ends the read with a clear message", async () => {
    const began = performance.now();
    const { requests, error } = await read("silent");
    assert(performance.now() - began < 3 * patience.totalMs);
    assert(requests > 2, `${requests} requests`);
    assert.match(error, new RegExp(`^The disc did not answer in ${requests} tries over \\d+ seconds .*alchemii serve is running\\.$`));
});

test("a refusal or a wrong answer ends the read at once", async () => {
    for (const status of [404, 416, 500, 200]) {
        assert.deepEqual(await read(status, "good"), { requests: 1, error: `Disc range returned HTTP ${status}.` });
    }
    assert.deepEqual(await read("other length", "good"), { requests: 1, error: "The served disc length changed." });
    // The rest of a broken read is refused: the server closed the image after a read error.
    assert.deepEqual(await read("half", 404, "good"), { requests: 2, error: "Disc range returned HTTP 404." });
});
