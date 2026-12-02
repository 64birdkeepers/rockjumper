// Repetitions of one atom scanned in place, where runs stop, what they leave to backtrack, bounds
// and unicode steps.
const log = [];

// A greedy class run, a greedy literal run, and the backtracking that has to give characters back.
function runsAndBacktracking(turns) {
    const text = '"' + "x".repeat(120) + '" tail ' + "ab".repeat(60) + " end";
    const quoted = /"([^"]*)"/;
    const giveBack = /^(x*)xxx/;
    const literal = /(a+)(ab)/;
    let total = 0;
    for (let i = 0; i < turns; i++) {
        total += quoted.exec(text)[1].length;
        total += giveBack.exec("x".repeat(40))[1].length;
        const held = literal.exec("a".repeat(20) + "ab");
        total += held[1].length + held[2].length;
    }
    return total;
}
log.push(runsAndBacktracking(20000));

// Bounded and non-greedy runs, the count is what decides, not where the subject ends.
function counted(turns) {
    const subject = "aaaaaaaaaaaaaaaaaaaa";
    const exactly = /^a{5}/, atMost = /^a{2,7}/, lazy = /^(a+?)b/, lazyRun = /^a{2,7}?a/;
    let total = 0;
    for (let i = 0; i < turns; i++) {
        total += exactly.exec(subject)[0].length;
        total += atMost.exec(subject)[0].length;
        total += lazy.exec("aaaab") ? lazy.exec("aaaab")[1].length : 0;
        total += lazyRun.exec(subject)[0].length;
        total += /^a{0,3}/.exec("")[0].length;
        total += /^a*$/.test(subject) ? 1 : 0;
    }
    return total;
}
log.push(counted(20000));

// A run that reaches the end of the subject, and one that matches nothing at all.
function edges(turns) {
    let total = 0;
    for (let i = 0; i < turns; i++) {
        total += /x*/.exec("")[0].length;
        total += /^(\d*)$/.exec("")[1].length;
        total += /a*/.exec("bbb")[0].length;
        total += /^[^\n]*/.exec("no newline here")[0].length;
        total += /\s+$/.test("trailing   ") ? 1 : 0;
    }
    return total;
}
log.push(edges(20000));

// Unicode mode steps by whole characters, so a run there takes the general path, a surrogate pair
// is one character and a class that admits it must not stop between its halves.
function astral(turns) {
    const text = "\u{1F600}\u{1F601}\u{1F602}abc";
    let total = 0;
    for (let i = 0; i < turns; i++) {
        total += /^[\u{1F600}-\u{1F64F}]+/u.exec(text)[0].length;
        total += /^.{3}/u.exec(text)[0].length;
        // The same subject without the flag, a surrogate is an ordinary code unit there, and the
        // run stops on the first one the class does not admit.
        total += /^[\uD800-\uDBFF]+/.exec(text)[0].length;
    }
    return total;
}
log.push(astral(20000));

// A long run whose class is not ASCII, which cannot take the byte-wise path.
function wide(turns) {
    const text = "äöü".repeat(80) + "!";
    let total = 0;
    for (let i = 0; i < turns; i++) total += /^[à-ÿ]+/.exec(text)[0].length;
    return total;
}
log.push(wide(20000));

print("regexp-runs " + log.join(","));
