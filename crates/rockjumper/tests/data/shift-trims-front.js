// `shift` of a long run trimming its front (`Run::trim_front`), runs of every size and kind
// shifted, collected and regrown.
function shiftTrimsFront() {
    function check(n, make) {
        const a = [];
        for (let i = 0; i < n; i++) a.push(make(i));
        let s = 0;
        for (let k = 0; k < n / 2; k++) {
            const v = a.shift();
            s += typeof v === 'number' ? v : v.x;
            if (k % 997 === 0) gc();
        }
        gc();
        for (let i = 0; i < n / 4; i++) a.push(make(i));
        for (let i = 0; i < 8; i++) a.unshift(make(1000 + i));
        gc();
        let t = 0;
        for (const v of a) t += typeof v === 'number' ? v : v.x;
        return [a.length, s, t, a.indexOf(a[a.length - 1])].join(':');
    }
    const out = [];
    for (const n of [20, 300, 5000, 40000]) {
        out.push(check(n, (i) => i), check(n, (i) => i + 0.5), check(n, (i) => ({ x: i })));
    }
    const answer = out.join(' ');
    // The expected answer, with `gc` exposed.
    const expected = '23:45:8183:22 23:50:8194.5:22 23:45:8183:22 233:11175:44478:232 233:11250:44594.5:232 233:11175:44478:232 3758:3123750:10162403:3757 3758:3125000:10164282:3757 3758:3123750:10162403:3757 30008:199990000:649993028:30007 30008:200000000:650008032:30007 30008:199990000:649993028:30007';
    return answer === expected ? 'shift ok' : answer;
}
const shiftTrimsFrontResult = shiftTrimsFront();
