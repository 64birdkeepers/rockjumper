// A `for…of` step reading elements as the classes it has met say, then meeting doubles, holes,
// objects and growing arrays.
function forOfElementClasses() {
    function sum(a) { let s = 0; for (const v of a) s += v; return s; }
    function walk(a, change) {
        const out = [];
        let i = 0;
        for (const v of a) { out.push(v); if (i++ === 1) change(a); }
        return out.join();
    }
    const smis = [...Array(64).keys()];
    let total = 0;
    for (let r = 0; r < 3000; r++) total += sum(smis);
    const answers = [total, sum([1.5, 2.25]), sum([1, , 3]), sum([1, 'b', 2]), sum([{ valueOf() { return 7; } }, 1])];
    for (let r = 0; r < 3000; r++) walk([1, 2, 3, 4], () => {});
    answers.push(
        walk([1, 2, 3, 4], (a) => { a[3] = 0.5; }),
        walk([1, 2, 3, 4], (a) => { delete a[2]; }),
        walk([1, 2, 3, 4], (a) => { a.length = 2; }),
        walk([1, 2, 3, 4], (a) => { a.push({ toString() { return 'o'; } }); }),
    );
    const answer = answers.join(' # ');
    // The expected answer.
    const expected = '6048000 # 3.75 # NaN # 1b2 # 8 # 1,2,3,0.5 # 1,2,,4 # 1,2 # 1,2,3,4,o';
    return answer === expected ? 'for of ok' : answer;
}
const forOfElementClassesResult = forOfElementClasses();
