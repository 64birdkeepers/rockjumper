// The same patterns over subjects held at different widths, Latin-1 subjects reaching the matcher
// as bytes.
const log = [];

// Two subjects of the same characters held differently, the second laid out as UTF-16 by an astral
// character added and cut.
function pair(text) {
    const narrow = text;
    const wide = (text + "\u{1F600}").slice(0, text.length);
    return [narrow, wide];
}

function bothWays(text, patterns) {
    const [narrow, wide] = pair(text);
    if (narrow.length !== wide.length) throw new Error("the pair is not the same text");
    const answers = [];
    for (const re of patterns) {
        const a = new RegExp(re.source, re.flags);
        const b = new RegExp(re.source, re.flags);
        const first = a.exec(narrow);
        const second = b.exec(wide);
        const one = first ? first.index + ":" + first.join("|") : "-";
        const two = second ? second.index + ":" + second.join("|") : "-";
        if (one !== two) throw new Error("width changed the answer for " + re + ": " + one + " vs " + two);
        answers.push(one);
    }
    return answers.join(";");
}

// ASCII, accented Latin-1 (narrow, every unit 0x80..0xFF), and a mixture.
log.push(bothWays("the quick brown fox jumps over the lazy dog", [
    /qu[a-z]+/, /\b\w{5}\b/, /o(.)e/, /z*/, /(dog)$/, /^the/, /[^aeiou]+/,
]));
log.push(bothWays("Ünïcödé näïve façade — Ärger mit Büchern, süß und zäh", [
    /[à-ÿ]+/, /\b\w+\b/, /ä(.)/, /ß/, /[^\x00-\x7F]+/, /(ü|ö|ä)+/i,
]));
log.push(bothWays("id_42 = value_7; other_9 = id_42 + 1;", [
    /([a-z_]+)_(\d+)/, /\d+/g, /=\s*(\S+)/, /;$/, /(\w+)\s*=\s*\1/,
]));

// A global scan, which is where the skipping runs, every match of a pattern whose first character
// is a single unit, over a subject that is mostly not that character.
function scan(text, source, flags) {
    const [narrow, wide] = pair(text);
    const counts = [];
    for (const subject of [narrow, wide]) {
        const re = new RegExp(source, flags);
        let total = 0, at = 0, found;
        while ((found = re.exec(subject)) !== null) {
            total += found.index + found[0].length;
            if (re.lastIndex === at) re.lastIndex++;
            at = re.lastIndex;
        }
        counts.push(total);
    }
    if (counts[0] !== counts[1]) throw new Error("width changed the scan for /" + source + "/");
    return counts[0];
}
const line = "name,value,kind;name,other,kind;näme,wert,art;" .repeat(40);
log.push(scan(line, "n[aä]me", "g"));
log.push(scan(line, ";", "g"));
log.push(scan(line, "[a-z]+", "g"));
log.push(scan(line, "ä", "g"));

// Replacement and splitting read the subject the same way.
function edits(text) {
    const [narrow, wide] = pair(text);
    const out = [];
    for (const subject of [narrow, wide]) {
        out.push(subject.replace(/[aä]/g, "*"));
        out.push(subject.replace(/(\w+)@(\w+)/g, "$2.$1"));
        out.push(subject.split(/[,;]/).length);
        out.push(subject.search(/ö|o/));
        out.push(subject.match(/\w+/g).length);
    }
    const half = out.length / 2;
    for (let i = 0; i < half; i++) {
        if (String(out[i]) !== String(out[i + half])) throw new Error("width changed edit " + i);
    }
    return out.slice(0, half).join("|");
}
log.push(edits("user@host, näme@wörter; other@place"));

// Case folding across the two widths, the narrow subject's 0xDF and 0xFF have upper-case mappings
// that are not one unit, which is the case an engine gets wrong when it assumes a byte round-trips.
function folding() {
    const [narrow, wide] = pair("straße ÿ Ÿ İ ß ss SS");
    const answers = [];
    for (const subject of [narrow, wide]) {
        answers.push(String(/STRASSE/i.test(subject)));
        answers.push(String(/ß/i.test(subject)));
        answers.push(String(/ÿ/i.test(subject)));
        answers.push(String(/İ/i.test(subject)));
        answers.push(String(subject.replace(/[ß]/gi, "?")));
    }
    const half = answers.length / 2;
    for (let i = 0; i < half; i++) {
        if (answers[i] !== answers[i + half]) throw new Error("width changed folding " + i);
    }
    return answers.slice(0, half).join(",");
}
log.push(folding());

// Sticky and anchored searches, where the starting position decides rather than the scan.
function positions() {
    const [narrow, wide] = pair("aaaäaaaäaaa");
    const answers = [];
    for (const subject of [narrow, wide]) {
        const sticky = /a+/y;
        sticky.lastIndex = 4;
        answers.push(String(sticky.exec(subject)));
        answers.push(String(/^a+/.exec(subject)));
        answers.push(String(/a+$/.exec(subject)));
        answers.push(String(subject.lastIndexOf("ä")));
    }
    const half = answers.length / 2;
    for (let i = 0; i < half; i++) {
        if (answers[i] !== answers[i + half]) throw new Error("width changed position " + i);
    }
    return answers.slice(0, half).join(",");
}
log.push(positions());

print("regexp-widths " + log.join(" "));
