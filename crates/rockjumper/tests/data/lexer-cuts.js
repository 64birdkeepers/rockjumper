// A lexer's cuts of each line, down to the empty rest, of a source with a dash in it.
const text = "  var a = 1; // a dash – here\n  let bb = 'xyz';\n\n  return a + bb; — \n";
const lines = text.split("\n");
function lex(line) {
    let input = line, tokens = [], empty = 0;
    while (input.length) {
        const k = input.charAt(0) === " " ? 1 : 2;
        tokens.push(input.slice(0, k));
        input = input.slice(k);
        if (input === "" && input.length === 0) empty++;
        if (input.substring(3, 3) === "") empty++;
        if (input.slice(input.length) === "") empty++;
        if (input.slice(-1, -2).length === 0) empty++;
    }
    return tokens.join("|") + "#" + empty;
}
let out = [];
for (let round = 0; round < 3000; round++) out = lines.map(lex);
out.join("/")
