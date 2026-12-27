// Loaded before the controller module (spec 06b): if the page fails to start or hits an error,
// say so on the phone instead of leaving a dead button.
"use strict";
(() => {
    const report = text => {
        const line = document.getElementById("cover-text");
        if (line) line.textContent = "Problem: " + String(text).slice(0, 300);
    };
    window.alchemiiReport = report;
    addEventListener("error", event => {
        if (event.message) {
            report(`${event.message} (${String(event.filename).split("/").pop()}:${event.lineno})`);
        } else if (event.target && event.target !== window) {
            report("could not load " + (event.target.src || event.target.tagName));
        }
    }, true);
    addEventListener("unhandledrejection", event => {
        report((event.reason && event.reason.message) || String(event.reason));
    });
    setTimeout(() => {
        if (!window.alchemiiRemoteReady) report("the controller script did not start");
    }, 5000);
})();
