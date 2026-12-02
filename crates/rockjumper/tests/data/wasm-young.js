// What only an old global or table holds, written later, survives the next minor collection
// (`data/wasm-young.wat`).
(() => {
    const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(YOUNG));
    minor();
    minor();
    // Out of line, so that no word of this frame is left holding what it made.
    const write = (round) => {
        e.hold({ round });
        e.make(round * 3);
        e.put(round & 3, { twice: round * 2 });
    };
    let kept = 0;
    for (let round = 0; round < 40; round += 1) {
        write(round);
        minor();
        let churn = [];
        for (let i = 0; i < 4000; i += 1) churn.push({ round: -1, twice: -1 });
        churn = null;
        if (e.held().round === round && e.made() === round * 3 && e.take(round & 3).twice === round * 2) kept += 1;
    }
    return String(kept);
})()
