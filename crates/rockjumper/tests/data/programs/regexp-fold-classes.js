// Keep dynamically compiled filters live, then apply each to its own input.
// Every distinct folded filter includes a capture and a repeated character class.
var filters = [], inputs = [];
for (var i = 0; i < 4000; i++) {
    var text = 'service-worker/request-complete/tenant-' + i + '/resource-' + (i * 7);
    filters.push(new RegExp('(' + text + ')/[a-z0-9_-]+', 'gi'));
    inputs.push('prefix ' + text + '/File_23 suffix');
}
function apply() {
    var total = 0;
    for (var i = 0; i < filters.length; i++) {
        filters[i].lastIndex = 0;
        if (filters[i].test(inputs[i])) total += filters[i].lastIndex;
    }
    return total;
}
print('regexp-fold-classes ' + apply());
