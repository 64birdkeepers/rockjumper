// Boolean validation and classification, with successful and failed matches.
// Input strings are prepared once so this measures searches and their result handling.
var inputs = ['name_42', 'INVALID SPACE', '2026-09-05', '/api/users/42',
              'hello@example.org', '12345', 'no-at-sign', '\u03b1\u03b2\u03b3'];
var patterns = [/^[a-z_][a-z_0-9]*$/i, /^\d{4}-\d{2}-\d{2}$/,
                /^\/api\/(users|items)\/\d+$/, /^([^@ ]+)@([^@ .]+)\.([a-z]+)$/i,
                /^\d+$/, /^\p{L}+$/u];
function validate(rounds) {
    var total = 0;
    for (var n = 0; n < rounds; n++) {
        for (var p = 0; p < patterns.length; p++) {
            for (var i = 0; i < inputs.length; i++) {
                if (patterns[p].test(inputs[i])) total += p + i + 1;
            }
        }
    }
    return total;
}
print('regexp-predicates ' + validate(6000));
