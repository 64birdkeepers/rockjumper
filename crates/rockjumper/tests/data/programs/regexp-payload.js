// Check the character alphabet and padding of a large encoded upload.
// A fixed input makes CPU time and peak RSS comparable across engine modes.
var alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
var payload = alphabet.repeat(131072); // 8 MiB of ASCII, representing 6 MiB of data.
var valid = payload.length % 4 === 0 && /^[A-Za-z0-9+/]+={0,2}$/.test(payload);
print('regexp-payload ' + payload.length + ' ' + valid + ' ' + payload.charCodeAt(payload.length - 1));
