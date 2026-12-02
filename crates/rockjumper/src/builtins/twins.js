// The built-ins that call back, as the specification spells them, for the compiler to inline where
// compiled code calls their natives, with a callback that is the caller's closure.

// `%Name` is a privileged engine operation (`builtins::twins::INTRINSICS`). No body holds a `try`,
// `arguments` or free name, `void 0` standing for `undefined`, so each can be inlined anywhere.

// Returned in `builtins::twins::TWINS`'s order, `reduce` and `reduceRight` twice each, without and
// with an initial value, and `sort` last.
(function () {
    "use strict";

    function forEach(callbackfn, thisArg) {
        const O = %ToObject(this, "Array.prototype.forEach");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        for (let k = 0; k < len; k++) {
            if (k in O) {
                %Call(callbackfn, thisArg, O[k], k, O);
                if (%OperationInterpreted()) return %ResumeArrayOperation(0, O, void 0, callbackfn, thisArg, len, k, 0, void 0, void 0);
            }
        }
        return void 0;
    }

    // The result stays presized and holey where the native packs one without gaps, as optimised
    // `map` results are elsewhere too.
    function map(callbackfn, thisArg) {
        const O = %ToObject(this, "Array.prototype.map");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        const A = %ArraySpeciesCreate(O, len);
        for (let k = 0; k < len; k++) {
            if (k in O) {
                const mapped = %Call(callbackfn, thisArg, O[k], k, O);
                if (%OperationInterpreted()) return %ResumeArrayOperation(1, O, A, callbackfn, thisArg, len, k, 0, void 0, mapped);
                %CreateDataPropertyOrThrow(A, k, mapped);
            }
        }
        return A;
    }

    function filter(callbackfn, thisArg) {
        const O = %ToObject(this, "Array.prototype.filter");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        const A = %FilterSpeciesCreate(O, len);
        let to = 0;
        for (let k = 0; k < len; k++) {
            if (k in O) {
                const kValue = O[k];
                const selected = %Call(callbackfn, thisArg, kValue, k, O);
                if (%OperationInterpreted()) return %ResumeArrayOperation(2, O, A, callbackfn, thisArg, len, k, to, kValue, selected);
                if (selected) {
                    %CreateDataPropertyOrThrow(A, to, kValue);
                    to++;
                }
            }
        }
        return A;
    }

    function some(callbackfn, thisArg) {
        const O = %ToObject(this, "Array.prototype.some");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        for (let k = 0; k < len; k++) {
            if (k in O && %Call(callbackfn, thisArg, O[k], k, O)) return true;
        }
        return false;
    }

    function every(callbackfn, thisArg) {
        const O = %ToObject(this, "Array.prototype.every");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        for (let k = 0; k < len; k++) {
            if (k in O && !%Call(callbackfn, thisArg, O[k], k, O)) return false;
        }
        return true;
    }

    // The four searches visit holes, a missing element is `undefined`, not skipped.
    function find(predicate, thisArg) {
        const O = %ToObject(this, "Array.prototype.find");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(predicate)) %ThrowCalledNonCallable(predicate);
        for (let k = 0; k < len; k++) {
            const kValue = O[k];
            if (%Call(predicate, thisArg, kValue, k, O)) return kValue;
        }
        return void 0;
    }

    function findIndex(predicate, thisArg) {
        const O = %ToObject(this, "Array.prototype.findIndex");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(predicate)) %ThrowCalledNonCallable(predicate);
        for (let k = 0; k < len; k++) {
            if (%Call(predicate, thisArg, O[k], k, O)) return k;
        }
        return -1;
    }

    function findLast(predicate, thisArg) {
        const O = %ToObject(this, "Array.prototype.findLast");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(predicate)) %ThrowCalledNonCallable(predicate);
        for (let k = len - 1; k >= 0; k--) {
            const kValue = O[k];
            if (%Call(predicate, thisArg, kValue, k, O)) return kValue;
        }
        return void 0;
    }

    function findLastIndex(predicate, thisArg) {
        const O = %ToObject(this, "Array.prototype.findLastIndex");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(predicate)) %ThrowCalledNonCallable(predicate);
        for (let k = len - 1; k >= 0; k--) {
            if (%Call(predicate, thisArg, O[k], k, O)) return k;
        }
        return -1;
    }

    // With no initial value the first *present* element is it, and a hole is not one.
    function reduce(callbackfn) {
        const O = %ToObject(this, "Array.prototype.reduce");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        let k = 0;
        let accumulator;
        let found = false;
        while (k < len && !found) {
            if (k in O) {
                accumulator = O[k];
                found = true;
            }
            k++;
        }
        if (!found) %ThrowReduceNoInitial();
        for (; k < len; k++) {
            if (k in O) {
                accumulator = %Call(callbackfn, void 0, accumulator, O[k], k, O);
                if (%OperationInterpreted()) return %ResumeArrayOperation(3, O, void 0, callbackfn, void 0, len, k + 1, 0, void 0, accumulator);
            }
        }
        return accumulator;
    }

    function reduceInitial(callbackfn, initialValue) {
        const O = %ToObject(this, "Array.prototype.reduce");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        let accumulator = initialValue;
        for (let k = 0; k < len; k++) {
            if (k in O) {
                accumulator = %Call(callbackfn, void 0, accumulator, O[k], k, O);
                if (%OperationInterpreted()) return %ResumeArrayOperation(3, O, void 0, callbackfn, void 0, len, k + 1, 0, void 0, accumulator);
            }
        }
        return accumulator;
    }

    function reduceRight(callbackfn) {
        const O = %ToObject(this, "Array.prototype.reduceRight");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        let k = len - 1;
        let accumulator;
        let found = false;
        while (k >= 0 && !found) {
            if (k in O) {
                accumulator = O[k];
                found = true;
            }
            k--;
        }
        if (!found) %ThrowReduceNoInitial();
        for (; k >= 0; k--) {
            if (k in O) {
                accumulator = %Call(callbackfn, void 0, accumulator, O[k], k, O);
                if (%OperationInterpreted()) return %ResumeArrayOperation(4, O, void 0, callbackfn, void 0, len, len - k, 0, void 0, accumulator);
            }
        }
        return accumulator;
    }

    function reduceRightInitial(callbackfn, initialValue) {
        const O = %ToObject(this, "Array.prototype.reduceRight");
        const len = %LengthOfArrayLike(O);
        if (!%IsCallable(callbackfn)) %ThrowCalledNonCallable(callbackfn);
        let accumulator = initialValue;
        for (let k = len - 1; k >= 0; k--) {
            if (k in O) {
                accumulator = %Call(callbackfn, void 0, accumulator, O[k], k, O);
                if (%OperationInterpreted()) return %ResumeArrayOperation(4, O, void 0, callbackfn, void 0, len, len - k, 0, void 0, accumulator);
            }
        }
        return accumulator;
    }

    // `sort` with a comparator as `SortIndexedProperties` spells it, `undefined`s counted, the rest
    // sorted stably. Long lists and no comparator go to the native.
    function sort(comparefn) {
        if (comparefn === void 0) return %Sort(this, comparefn);
        if (!%IsCallable(comparefn)) %ThrowBadComparator(comparefn);
        const O = %ToObject(this, "Array.prototype.sort");
        const len = %LengthOfArrayLike(O);
        if (len > 24) return %SortObject(O, len, comparefn);
        const items = %NewList(len);
        let n = 0;
        let undefs = 0;
        for (let k = 0; k < len; k++) {
            if (k in O) {
                const kValue = O[k];
                if (kValue === void 0) {
                    undefs++;
                } else {
                    // Defined, not set, a hole of the list would ask the prototypes for a setter.
                    %CreateDataPropertyOrThrow(items, n, kValue);
                    n++;
                }
            }
        }
        if (n > 1) {
            // The native's steps for a short list, TimSort's first run then binary insertion, so an
            // inconsistent comparator leaves the order the native leaves.
            let run = 2;
            const descending = +%Call(comparefn, void 0, items[1], items[0]) < 0;
            while (run < n) {
                if (descending === !(+%Call(comparefn, void 0, items[run], items[run - 1]) < 0)) break;
                run++;
            }
            if (descending) {
                for (let lo = 0, hi = run - 1; lo < hi; lo++, hi--) {
                    const t = items[lo];
                    items[lo] = items[hi];
                    items[hi] = t;
                }
            }
            for (; run < n; run++) {
                const pivot = items[run];
                let left = 0;
                let right = run;
                while (left < right) {
                    const middle = left + ((right - left) >> 1);
                    if (+%Call(comparefn, void 0, pivot, items[middle]) < 0) right = middle;
                    else left = middle + 1;
                }
                for (let at = run; at > left; at--) items[at] = items[at - 1];
                items[left] = pivot;
            }
        }
        let j = 0;
        for (; j < n; j++) O[j] = items[j];
        for (; j < n + undefs; j++) O[j] = void 0;
        for (; j < len; j++) delete O[j];
        return O;
    }

    // TimSort as the native sorts (`builtins::array::merge_sort_with`), each comparison a call from
    // compiled code. Called, never inlined, and a `NaN` answer is equal.
    function timSort(list, n, comparefn) {
        if (n <= 1) return void 0;
        // CPython's `minrun_next`, as `merge_sort_with` computes it.
        let step = n;
        let mask = 0;
        while (step >= 64) {
            step = (step - step % 2) / 2;
            mask = mask * 2 + 1;
        }
        const threshold = mask + 1;
        const remainder = n % threshold;
        let accumulated = 0;
        // The run stack, three words a run, base, length, power, as deep as the merge tree.
        let depth = 3;
        for (let left = n; left > 0; left = (left - left % 2) / 2) depth++;
        const runs = %NewList(3 * depth);
        for (let k = 0; k < 3 * depth; k++) %CreateDataPropertyOrThrow(runs, k, 0);
        // A merge copies the shorter run aside, which is at most half of them.
        const half = (n - n % 2) / 2 + 1;
        const scratch = %NewList(half);
        for (let k = 0; k < half; k++) %CreateDataPropertyOrThrow(scratch, k, void 0);
        let top = 0;
        let gallop = 7;
        let low = 0;
        while (low < n) {
            accumulated += remainder;
            let minimum = step;
            if (accumulated >= threshold) {
                accumulated -= threshold;
                minimum++;
            }
            let run = timSortRun(list, low, n, comparefn);
            if (run < minimum) {
                const forced = minimum < n - low ? minimum : n - low;
                timSortInsert(list, low, low + run, low + forced, comparefn);
                run = forced;
            }
            const power = top > 0 ? timSortPower(runs[3 * top - 3], runs[3 * top - 2], run, n) : 0;
            while (top > 1 && runs[3 * top - 1] > power) {
                gallop = timSortMergeAt(list, scratch, runs, top - 2, top, comparefn, gallop);
                top--;
            }
            runs[3 * top] = low;
            runs[3 * top + 1] = run;
            runs[3 * top + 2] = power;
            top++;
            low += run;
        }
        while (top > 1) {
            let at = top - 2;
            if (at > 0 && runs[3 * at - 2] < runs[3 * at + 4]) at--;
            gallop = timSortMergeAt(list, scratch, runs, at, top, comparefn, gallop);
            top--;
        }
        return void 0;
    }

    // `node_power`, the depth of the boundary between two neighbouring runs in the merge tree, in
    // doubles, which hold the doubled positions exactly.
    function timSortPower(s1, n1, n2, n) {
        let a = 2 * s1 + n1;
        let b = 2 * s1 + 2 * n1 + n2;
        let power = 0;
        for (;;) {
            power++;
            if (a >= n) {
                a -= n;
                b -= n;
            } else if (b >= n) {
                return power;
            }
            a *= 2;
            b *= 2;
        }
    }

    // `count_and_make_run`, the run at `low`, a strictly descending one reversed.
    function timSortRun(list, low, n, comparefn) {
        if (low + 1 >= n) return 1;
        const descending = +%Call(comparefn, void 0, list[low + 1], list[low]) < 0;
        let at = low + 2;
        while (at < n) {
            if (descending === !(+%Call(comparefn, void 0, list[at], list[at - 1]) < 0)) break;
            at++;
        }
        if (descending) {
            for (let lo = low, hi = at - 1; lo < hi; lo++, hi--) {
                const held = list[lo];
                list[lo] = list[hi];
                list[hi] = held;
            }
        }
        return at - low;
    }

    // `binary_insertion`, `[low, high)` with `[low, start)` in order.
    function timSortInsert(list, low, start, high, comparefn) {
        for (let at = start === low ? low + 1 : start; at < high; at++) {
            const pivot = list[at];
            let left = low;
            let right = at;
            while (left < right) {
                const middle = left + (right - left - (right - left) % 2) / 2;
                if (+%Call(comparefn, void 0, pivot, list[middle]) < 0) right = middle;
                else left = middle + 1;
            }
            for (let to = at; to > left; to--) list[to] = list[to - 1];
            list[left] = pivot;
        }
    }

    // `gallop_left`, the leftmost place in `[base, base + len)` of `values` for `key`.
    function timSortGallopLeft(values, key, base, len, hint, comparefn) {
        let last = 0;
        let offset = 1;
        if (+%Call(comparefn, void 0, key, values[base + hint]) > 0) {
            const furthest = len - hint;
            while (offset < furthest) {
                if (!(+%Call(comparefn, void 0, key, values[base + hint + offset]) > 0)) break;
                last = offset;
                offset = offset * 2 + 1;
            }
            if (offset > furthest) offset = furthest;
            last += hint;
            offset += hint;
        } else {
            const furthest = hint + 1;
            while (offset < furthest) {
                if (+%Call(comparefn, void 0, key, values[base + hint - offset]) > 0) break;
                last = offset;
                offset = offset * 2 + 1;
            }
            if (offset > furthest) offset = furthest;
            const held = last;
            last = hint - offset;
            offset = hint - held;
        }
        last++;
        while (last < offset) {
            const middle = last + (offset - last - (offset - last) % 2) / 2;
            if (+%Call(comparefn, void 0, key, values[base + middle]) > 0) last = middle + 1;
            else offset = middle;
        }
        return offset;
    }

    // `gallop_right`, the same, ties to the key's left.
    function timSortGallopRight(values, key, base, len, hint, comparefn) {
        let last = 0;
        let offset = 1;
        if (+%Call(comparefn, void 0, key, values[base + hint]) < 0) {
            const furthest = hint + 1;
            while (offset < furthest) {
                if (!(+%Call(comparefn, void 0, key, values[base + hint - offset]) < 0)) break;
                last = offset;
                offset = offset * 2 + 1;
            }
            if (offset > furthest) offset = furthest;
            const held = last;
            last = hint - offset;
            offset = hint - held;
        } else {
            const furthest = len - hint;
            while (offset < furthest) {
                if (+%Call(comparefn, void 0, key, values[base + hint + offset]) < 0) break;
                last = offset;
                offset = offset * 2 + 1;
            }
            if (offset > furthest) offset = furthest;
            last += hint;
            offset += hint;
        }
        last++;
        while (last < offset) {
            const middle = last + (offset - last - (offset - last) % 2) / 2;
            if (+%Call(comparefn, void 0, key, values[base + middle]) < 0) offset = middle;
            else last = middle + 1;
        }
        return offset;
    }

    // `merge_at`, the runs `at` and `at + 1` of the `top` on the stack made one. Answers the
    // gallop threshold as the merge left it.
    function timSortMergeAt(list, scratch, runs, at, top, comparefn, gallop) {
        const baseL = runs[3 * at];
        const lenL = runs[3 * at + 1];
        const baseR = runs[3 * at + 3];
        const lenR = runs[3 * at + 4];
        runs[3 * at + 1] = lenL + lenR;
        for (let k = 3 * at + 3; k < 3 * top - 3; k++) runs[k] = runs[k + 3];
        const skipped = timSortGallopRight(list, list[baseR], baseL, lenL, 0, comparefn);
        const baseA = baseL + skipped;
        const lenA = lenL - skipped;
        if (lenA === 0) return gallop;
        const lenB = timSortGallopLeft(list, list[baseA + lenA - 1], baseR, lenR, lenR - 1, comparefn);
        if (lenB === 0) return gallop;
        return lenA <= lenB
            ? timSortMergeLow(list, scratch, baseA, lenA, baseR, lenB, comparefn, gallop)
            : timSortMergeHigh(list, scratch, baseA, lenA, baseR, lenB, comparefn, gallop);
    }

    // `merge_low`, the first run copied aside, filled forwards.
    function timSortMergeLow(list, scratch, baseA, lenA, baseB, lenB, comparefn, gallop) {
        for (let k = 0; k < lenA; k++) scratch[k] = list[baseA + k];
        let cursorA = 0;
        let cursorB = baseB;
        let dest = baseA;
        list[dest++] = list[cursorB++];
        lenB--;
        if (lenB === 0) {
            for (let k = 0; k < lenA; k++) list[dest + k] = scratch[cursorA + k];
            return gallop;
        }
        if (lenA === 1) {
            for (let k = 0; k < lenB; k++) list[dest + k] = list[cursorB + k];
            list[dest + lenB] = scratch[cursorA];
            return gallop;
        }
        let threshold = gallop;
        merging: for (;;) {
            let winsA = 0;
            let winsB = 0;
            for (;;) {
                if (+%Call(comparefn, void 0, list[cursorB], scratch[cursorA]) < 0) {
                    list[dest++] = list[cursorB++];
                    lenB--;
                    winsB++;
                    winsA = 0;
                    if (lenB === 0) break merging;
                } else {
                    list[dest++] = scratch[cursorA++];
                    lenA--;
                    winsA++;
                    winsB = 0;
                    if (lenA === 1) break merging;
                }
                if (winsA >= threshold || winsB >= threshold) break;
            }
            for (;;) {
                const run = timSortGallopRight(scratch, list[cursorB], cursorA, lenA, 0, comparefn);
                if (run !== 0) {
                    for (let k = 0; k < run; k++) list[dest + k] = scratch[cursorA + k];
                    dest += run;
                    cursorA += run;
                    lenA -= run;
                    if (lenA <= 1) break merging;
                }
                list[dest++] = list[cursorB++];
                lenB--;
                if (lenB === 0) break merging;
                const other = timSortGallopLeft(list, scratch[cursorA], cursorB, lenB, 0, comparefn);
                if (other !== 0) {
                    for (let k = 0; k < other; k++) list[dest + k] = list[cursorB + k];
                    dest += other;
                    cursorB += other;
                    lenB -= other;
                    if (lenB === 0) break merging;
                }
                list[dest++] = scratch[cursorA++];
                lenA--;
                if (lenA === 1) break merging;
                threshold = threshold > 0 ? threshold - 1 : 0;
                if (run < 7 && other < 7) break;
            }
            threshold += 2;
        }
        if (lenA === 1) {
            for (let k = 0; k < lenB; k++) list[dest + k] = list[cursorB + k];
            list[dest + lenB] = scratch[cursorA];
        } else if (lenA === 0) {
            // A comparator that contradicts itself, what is left of the second run moves down.
            for (let k = 0; k < lenB; k++) list[dest + k] = list[cursorB + k];
        } else {
            for (let k = 0; k < lenA; k++) list[dest + k] = scratch[cursorA + k];
        }
        return threshold > 1 ? threshold : 1;
    }

    // `merge_high`, the second run copied aside, filled backwards.
    function timSortMergeHigh(list, scratch, baseA, lenA, baseB, lenB, comparefn, gallop) {
        for (let k = 0; k < lenB; k++) scratch[k] = list[baseB + k];
        let cursorA = baseA + lenA - 1;
        let cursorB = lenB - 1;
        let dest = baseB + lenB - 1;
        list[dest--] = list[cursorA--];
        lenA--;
        if (lenA === 0) {
            const at = dest - lenB + 1;
            for (let k = 0; k < lenB; k++) list[at + k] = scratch[k];
            return gallop;
        }
        if (lenB === 1) {
            dest -= lenA;
            cursorA -= lenA;
            for (let k = lenA - 1; k >= 0; k--) list[dest + 1 + k] = list[cursorA + 1 + k];
            list[dest] = scratch[cursorB];
            return gallop;
        }
        let threshold = gallop;
        merging: for (;;) {
            let winsA = 0;
            let winsB = 0;
            for (;;) {
                if (+%Call(comparefn, void 0, scratch[cursorB], list[cursorA]) < 0) {
                    list[dest--] = list[cursorA--];
                    lenA--;
                    winsA++;
                    winsB = 0;
                    if (lenA === 0) break merging;
                } else {
                    list[dest--] = scratch[cursorB--];
                    lenB--;
                    winsB++;
                    winsA = 0;
                    if (lenB === 1) break merging;
                }
                if (winsA >= threshold || winsB >= threshold) break;
            }
            for (;;) {
                const run = lenA - timSortGallopRight(list, scratch[cursorB], baseA, lenA, lenA - 1, comparefn);
                if (run !== 0) {
                    dest -= run;
                    cursorA -= run;
                    lenA -= run;
                    for (let k = run - 1; k >= 0; k--) list[dest + 1 + k] = list[cursorA + 1 + k];
                    if (lenA === 0) break merging;
                }
                list[dest--] = scratch[cursorB--];
                lenB--;
                if (lenB === 1) break merging;
                const other = lenB - timSortGallopLeft(scratch, list[cursorA], 0, lenB, lenB - 1, comparefn);
                if (other !== 0) {
                    dest -= other;
                    cursorB -= other;
                    lenB -= other;
                    for (let k = 0; k < other; k++) list[dest + 1 + k] = scratch[cursorB + 1 + k];
                    if (lenB <= 1) break merging;
                }
                list[dest--] = list[cursorA--];
                lenA--;
                if (lenA === 0) break merging;
                threshold = threshold > 0 ? threshold - 1 : 0;
                if (run < 7 && other < 7) break;
            }
            threshold += 2;
        }
        if (lenB === 1) {
            dest -= lenA;
            cursorA -= lenA;
            for (let k = lenA - 1; k >= 0; k--) list[dest + 1 + k] = list[cursorA + 1 + k];
            list[dest] = scratch[cursorB];
        } else if (lenB !== 0) {
            const at = dest - lenB + 1;
            for (let k = 0; k < lenB; k++) list[at + k] = scratch[k];
        }
        return threshold > 1 ? threshold : 1;
    }

    return [forEach, map, filter, some, every, find, findIndex, findLast, findLastIndex,
        reduce, reduceInitial, reduceRight, reduceRightInitial, sort, timSort];
})()
