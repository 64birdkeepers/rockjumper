// Keep dynamically compiled filters live, then apply each to its own input.
// Most filters are fixed text, every eighth includes a capture and repetition.
var filters = [], inputs = [];
for (var i = 0; i < 4000; i++) {
    var text = 'service-worker/request-complete/tenant-' + i + '/resource-' + (i * 7);
    filters.push(new RegExp(i % 8 ? text : '(' + text + ')+', 'g'));
    inputs.push('prefix ' + text + ' suffix');
}
function apply() {
    var total = 0;
    for (var i = 0; i < filters.length; i++) {
        filters[i].lastIndex = 0;
        if (filters[i].test(inputs[i])) total += filters[i].lastIndex;
    }
    return total;
}
print('regexp-compile ' + apply());
