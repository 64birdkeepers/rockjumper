// Build distinct case-insensitive routing filters, keep them live, and apply each once.
// This includes compilation cost that a long-lived folded matcher can amortize.
var filters = [], inputs = [];
for (var i = 0; i < 4000; i++) {
    var text = 'service-worker/request-complete/tenant-' + i + '/resource-' + (i * 7);
    filters.push(new RegExp(i % 8 ? text : '(' + text + ')+', 'gi'));
    inputs.push('prefix ' + (i % 2 ? text.toUpperCase() : text) + ' suffix');
}
function apply() {
    var total = 0;
    for (var i = 0; i < filters.length; i++) {
        filters[i].lastIndex = 0;
        if (filters[i].test(inputs[i])) total += filters[i].lastIndex;
    }
    return total;
}
print('regexp-fold-compile ' + apply());
