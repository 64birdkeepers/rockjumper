// An async generator awaiting a `for await` step while other jobs ask for more, its requests queued
// rather than resumed as at a `yield`.
async function* inner(n) { for (let i = 0; i < n; i++) yield i; }
async function* evens(n) { for await (const x of inner(n)) { if (x % 2) continue; yield x * 10; } }
async function round(n) {
  const g = evens(n);
  const asked = [];
  const asker = async () => { for (let i = 0; i < n; i++) { await null; asked.push(g.next()); } };
  const reader = async () => { const seen = []; for (let i = 0; i < 6; i++) seen.push((await g.next()).value); return seen; };
  const [, seen] = await Promise.all([asker(), reader()]);
  const rest = (await Promise.all(asked)).map((a) => a.done ? "d" : a.value);
  return seen.join(",") + "/" + rest.join(",");
}
async function main() {
  for (let r = 0; r < 300; r++) await round(16);
  const out = [];
  for (let r = 0; r < 5; r++) out.push(await round(16 + r));
  return out.join(" | ");
}
var asyncgenBusyResult;
main().then((r) => { asyncgenBusyResult = r; }, (e) => { asyncgenBusyResult = "error " + e; });
