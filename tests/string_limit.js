(() => {
    const out = [];
    const say = (name, make) => {
        let what;
        try {
            what = make().length;
        } catch (e) {
            what = String(e);
        }
        out.push(`${name}: ${what}`);
    };
    const half = "a".repeat(2 ** 28);
    const rest = half.slice(24);
    const piece = "b".repeat(2 ** 14);
    const many = "a".repeat(2 ** 16);
    say("two texts", () => half + half);
    say("two texts that fit", () => half + rest);
    say("a template", () => `${half}${half}${half}`);
    say("a number", () => half + rest + 1.5);
    say("true", () => half + half.slice(28) + true);
    say("undefined", () => undefined + (half + rest));
    say("concat", () => half.concat(half, "b"));
    say("replaceAll", () => many.replaceAll("a", piece));
    say("replaceAll of nothing", () => many.replaceAll("", piece));
    say("replace by a text", () => "aaa".replace(/a/g, half));
    say("replace by a pattern", () => "aaa".replace(/(a)/g, "$1" + half));
    say("replace by a function", () => many.replace(/a/g, () => piece));
    say("holes", () => new Array(2 ** 32 - 1).join("ab"));
    say("raw", () => String.raw({ raw: [half, half, half] }));
    say("join", () => [half, half, half].join());
    say("join of objects", () => [half, { toString: () => half }, half].join(""));
    say("doubled", () => {
        let s = "é";
        while (true) s += s;
    });
    return out.join("\n");
})();
