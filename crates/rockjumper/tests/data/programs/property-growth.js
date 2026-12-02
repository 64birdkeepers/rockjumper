// Long-lived records gain metadata while their frequently read fields stay in place.
// Both own fields and inherited defaults must remain cheap after the reader has warmed up.
function sumFields(record, count) {
    var total = 0;
    for (var i = 0; i < count; i++) total += record.left + record.right;
    return total;
}

var total = 0;
var initial = {left: 1, right: 2};
for (var i = 0; i < 200; i++) total += sumFields(initial, 64);

for (var round = 0; round < 12; round++) {
    var own = {left: round, right: round + 1};
    var defaults = {padding0: 0, padding1: 1, padding2: 2,
                    left: round + 2, right: round + 3};
    var inherited = Object.create(defaults);
    for (var stage = 0; stage < 24; stage++) {
        own['metadata' + stage] = stage;
        inherited['metadata' + stage] = stage;
        total += sumFields(own, 4096);
        total += sumFields(inherited, 4096);
        // A data-slot cache must load the current value, including a prototype's changed value.
        own.left++;
        defaults.right++;
    }
}
print('property-growth ' + total);
