// `(x << k) >> k` of a word already fitting (the range pass) and constants' truth by their bits
// (the fold pass).
var signExtensionsResult = (function () {
  const bytes = new Int8Array(256), words = new Int32Array(256), shorts = new Int16Array(64);
  for (let i = 0; i < 256; i++) { bytes[i] = i * 7; words[i] = (i * 2654435761) | 0; }
  for (let i = 0; i < 64; i++) shorts[i] = i * 1031;
  function signedBytes(n) { let s = 0; for (let i = 0; i < n; i++) { const v = bytes[i]; s = (s + ((v << 24) >> 24)) | 0; } return s; }
  function unsignedBytes(n) { let s = 0; for (let i = 0; i < n; i++) { const v = bytes[i] & 255; s = (s + ((v << 24) >> 24)) | 0; } return s; }
  function halves(n) { let s = 0; for (let i = 0; i < n; i++) { const v = shorts[i]; s = (s + ((v << 16) >> 16) + ((v << 24) >> 24)) | 0; } return s; }
  function wide(n) { let s = 0; for (let i = 0; i < n; i++) { const v = words[i] >> 20; s = (s + ((v << 24) >> 24) + ((v << 20) >> 20)) | 0; } return s; }
  function once(n) { let s = 0; do { s = (s + n) | 0; if (n > 100) break; s = (s * 3) | 0; } while (0); return s; }
  function falsy(n) { let s = 0; do { s++; } while (null); do { s += 2; } while (undefined); do { s += 3; } while (""); do { s += 4; } while (-0); do { s += 5; } while (NaN); return s + n; }
  function truthy(n) { let s = 0; while (1) { s++; if (s >= n) break; } while (true) { s += 2; if (s > n + 5) break; } while (0.5) { s += 3; if (s > n + 20) break; } return s; }
  function cases() {
    return [signedBytes(256), unsignedBytes(256), halves(64), wide(256), once(5), once(500), falsy(1), truthy(10)].join(",");
  }
  const reference = cases();
  let same = true;
  for (let i = 0; i < 3000 && same; i++) same = cases() === reference;
  return same ? "sign extensions ok" : "sign extensions failed " + cases() + " against " + reference;
})();
