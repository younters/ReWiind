import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync, rmSync, statfsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Chrome creates per-process directories outside --user-data-dir. Give the
// whole process tree a private scratch directory so a crash leaves no debris.
// Only chrome_compare.py owns a profile that spans two browser processes.
// `timeout` bounds the wait for every Chrome process to go away after the run.

// On macOS Chrome starts Google's updater, which inherits its stderr and can hold it open for
// more than 30 s after Chrome is gone. So the pipe closing cannot be the only sign of a clean
// exit there: wait for the processes that name this run's profile instead.
function profileProcesses(profile) {
    const listing = execFileSync("/bin/ps", ["-Aww", "-o", "pid=,command="],
        { encoding: "utf8", maxBuffer: 2 ** 27 });
    return listing.split("\n").filter(line => line.includes(`--user-data-dir=${profile}`))
        .map(line => Number.parseInt(line, 10)).filter(pid => pid !== process.pid);
}

async function gone(pids) {
    const running = pid => {
        try {
            return process.kill(pid, 0);
        } catch {
            return false;
        }
    };
    while (pids.some(running)) await new Promise(resolve => setTimeout(resolve, 20));
}

export function startChrome(executable, flags, { directory = tmpdir(), sharedProfile, timeout = 30_000 } = {}) {
    if (process.platform === "linux") {
        const { blocks, bfree, bsize } = statfsSync("/tmp");
        const mib = n => Math.round(n * bsize / 2 ** 20);
        console.error(`Chrome preflight: /tmp ${mib(blocks - bfree)} MiB used, ${mib(bfree)} MiB free`);
    }
    // Leave room for Chrome's SingletonSocket in a Unix-domain socket path.
    const scratch = mkdtempSync(join(directory, "pp-"));
    const profile = sharedProfile ?? join(scratch, "profile");
    const remove = () => rmSync(scratch, { recursive: true, force: true, maxRetries: 4 });
    let browser;
    try {
        // Without its own keychain macOS Chrome waits for ever under a HOME that has none.
        browser = spawn(executable, [...flags, `--user-data-dir=${profile}`, "--use-mock-keychain", "about:blank"], {
            env: { ...process.env, TMPDIR: scratch, TMP: scratch, TEMP: scratch },
            stdio: ["ignore", "ignore", "pipe"],
        });
    } catch (error) {
        remove();
        throw error;
    }

    browser.stderr.resume();
    const closed = new Promise(resolve => browser.once("close", resolve));
    const exited = new Promise(resolve => browser.once("exit", resolve));
    const alive = () => browser.pid && browser.exitCode === null && browser.signalCode === null;
    const cleanup = () => {
        if (alive()) browser.kill("SIGKILL");
        browser.stderr.destroy();
        remove();
    };
    const interrupt = () => process.exit(1);
    const signals = ["SIGINT", "SIGTERM", "SIGHUP"];
    process.once("exit", cleanup);
    for (const signal of signals) process.once(signal, interrupt);

    // A crash can leave a pending DevTools command with no reply.
    const failed = (error, signal) => {
        console.error("Chrome stopped unexpectedly:", signal ?? error);
        process.exit(1);
    };
    browser.once("error", failed);
    browser.once("exit", failed);

    async function close(afterExit) {
        browser.off("exit", failed);
        let timer;
        try {
            const ours = process.platform === "darwin" ? profileProcesses(profile) : [];
            const left = ours.length ? exited.then(() => gone(ours)) : closed;
            if (alive()) browser.kill("SIGTERM");
            const deadline = new Promise((_, reject) => {
                timer = setTimeout(() => reject(new Error("Chrome did not exit cleanly")), timeout);
            });
            await Promise.race([closed, left, deadline]);
            afterExit?.();
        } finally {
            clearTimeout(timer);
            cleanup();
            process.off("exit", cleanup);
            for (const signal of signals) process.off(signal, interrupt);
        }
    }
    return { browser, profile, close };
}
