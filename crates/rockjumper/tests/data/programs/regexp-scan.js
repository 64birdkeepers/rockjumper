// Where a match may begin, worked out before the pattern is tried, asked of every subject position.
const log = [];

function all(re, subject) {
  const out = [];
  const global = new RegExp(re.source, re.flags.includes("g") ? re.flags : re.flags + "g");
  let found;
  while ((found = global.exec(subject)) !== null) {
    out.push(found.index + ":" + found[0]);
    if (found[0] === "") { global.lastIndex += 1; }
  }
  return out.join(",");
}

const hay = "abcdefghij".repeat(400) + "needle" + "klmnopqrst".repeat(400);

// A first unit that is rare, one that is common, and one that admits everything so the *second*
// unit decides.
log.push(all(/n[e]edle+/, hay));
log.push(all(/a[b]c/, hay).length);
log.push(all(/.needle/, hay));
log.push(all(/[\s\S]eedle/, hay));
// Two units where the first admits everything and the second is rare.
log.push(all(/.n[e]/, hay));

// Anchored, sticky, and empty matches, each of which the scan has to leave alone.
log.push(all(/^abc/, hay));
log.push(all(/(?:)/, "abc"));
log.push(all(/b*/, "abbbc"));
const sticky = /cde/y;
sticky.lastIndex = 2;
log.push(sticky.test(hay) + ":" + sticky.lastIndex);
sticky.lastIndex = 3;
log.push(sticky.test(hay) + ":" + sticky.lastIndex);

// Unicode mode, where a position inside a surrogate pair is not one a match may begin at.
const emoji = "x\u{1F600}y\u{1F600}z";
log.push(all(/\u{1F600}/gu, emoji));
log.push(all(/./gu, emoji));
log.push(all(/[\u{1F600}]y/gu, emoji));
// And the same pattern without the flag, where the units are separate positions.
log.push(all(/😀/g, emoji));

// A subject that is not Latin-1, so the scan runs over sixteen-bit units.
const wide = "αβγδε".repeat(300) + "ζη" + "θικλμ".repeat(300);
log.push(all(/ζ[η]/, wide));
log.push(all(/.ζ/, wide));

// Case-insensitive, where the set a match may begin with has both cases in it.
log.push(all(/NeEdLe/i, hay));
log.push(all(/[nN]eedle/, hay));

print("regexp-scan " + log.join(";"));
