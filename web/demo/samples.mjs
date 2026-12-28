// The demo advertises small homebrew discs. Only the game the player chooses
// goes through the regular browser compiler and into the local library.
export function readCatalog(list) {
    const digest = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
    if (!Array.isArray(list)) return [];
    return list.filter(item => item && ["crater", "maze", "triangle"].includes(item.slug)
        && digest(item.key) && digest(item.sha256)
        && item.file === `${item.slug}-${item.sha256.slice(0, 12)}.iso`
        && [item.name, item.maker, item.code, item.detail, item.pad].every(value => typeof value === "string" && value));
}

export function libraryWithSamples(installed, samples) {
    const titles = new Map(installed.map(game => [game.key, game]));
    for (const sample of samples) {
        const { key, code } = sample;
        const game = titles.get(key);
        titles.set(key, { ...game, key, code, platform: "GameCube", sample, pending: !game });
    }
    return [...titles.values()];
}

export async function download(sample) {
    const response = await fetch("./samples/" + sample.file, { redirect: "error", cache: "no-store" }).catch(() => undefined);
    if (!response?.ok) throw new Error("Connect to the internet and try the sample again.");
    const bytes = await response.arrayBuffer();
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    if (Array.from(hash, n => n.toString(16).padStart(2, "0")).join("") !== sample.sha256) {
        throw new Error("The download didn’t match the sample. Reload the library and try again.");
    }
    return new File([bytes], sample.name + ".iso");
}

// Match the shelf's full-size covers so the lettering stays sharp on the
// larger game page. Keep the wordmark inside the central band.
export function sampleBanner(sample) {
    const art = document.createElement("canvas");
    art.width = 504;
    art.height = 378;
    const ctx = art.getContext("2d");
    ctx.translate(0, art.height / 2);
    ctx.scale(art.width / 384, art.width / 384);
    ctx.translate(0, -64);
    const ground = (a, b) => {
        const fill = ctx.createLinearGradient(0, 0, 384, 128);
        fill.addColorStop(0, a);
        fill.addColorStop(1, b);
        ctx.fillStyle = fill;
        ctx.fillRect(0, -80, 384, 288);
    };
    const shape = (color, path) => {
        ctx.fillStyle = color;
        ctx.fill(new Path2D(path));
    };
    const label = (text, x, y, width, size, color) => {
        ctx.font = `900 ${size}px system-ui, sans-serif`;
        ctx.fillStyle = color;
        ctx.fillText(text, x, y, width);
    };
    if (sample.slug === "crater") {
        ground("#522365", "#231744");
        ctx.fillStyle = "#fcdab7";
        for (let i = 1; i <= 58; i++) {
            const x = i * 179 % 380, y = (i * 47 + i * i * 13) % 280 - 76;
            if (x < 116 || y < 11 || y > 112) ctx.fillRect(x, y, 1 + i % 3, 1 + i % 3);
        }
        shape("#ed725b", "M-1 40L35 22L65 39L58 70L28 88L-1 74Z");
        shape("#ffa35b", "M-1 40L35 22L65 39L30 35L-1 58Z");
        shape("#b73e55", "M10 54L24 46L32 55L26 65L12 64ZM39 39L53 43L45 50L36 48Z");
        shape("#ffbe53", "M68 96L30 119L60 83Z");
        shape("#ffffff", "M114 18L90 100L71 81L43 63Z");
        shape("#49c8ff", "M114 18L90 100L71 81Z");
        label("CRATER", 129, 61, 231, 58, "#fff8d1");
        label("CRACKDOWN", 130, 104, 232, 46, "#ffb849");
    } else if (sample.slug === "maze") {
        ground("#145a57", "#09313b");
        ctx.lineWidth = 8;
        ctx.strokeStyle = "#63e1af";
        ctx.stroke(new Path2D("M30 17H107V109H18V45H49V76H78V46H64M18 17V31M18 76H32M107 76H92"));
        shape("#ffdf59", "M11 16L19 8L27 16L19 24ZM84 93L92 85L100 93L92 101Z");
        label("MAZE", 130, 62, 225, 63, "#eeffef");
        label("THINGIE", 130, 108, 228, 52, "#ffdf59");
    } else {
        ground("#152857", "#111630");
        shape("#43d7ff", "M18 8L100 34L22 67Z");
        shape("#147bc8", "M18 8L100 34L39 36Z");
        shape("#ff607a", "M105 118L24 94L103 58Z");
        shape("#b32469", "M105 118L24 94L86 89Z");
        label("TRIANGLE", 126, 62, 240, 52, "#eefbff");
        label("TRANSMISSION", 127, 103, 238, 43, "#59dcff");
    }
    const cover = new Uint8Array(ctx.getImageData(0, 0, art.width, art.height).data.buffer);
    return { name: sample.name, full_name: sample.name, maker: sample.maker, description: sample.detail, cover };
}
