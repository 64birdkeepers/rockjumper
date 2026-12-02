function levenshteinWithMax(e,t,n){let r=new Array(t.length+1),i=new Array(t.length+1);const o=n+.01;for(let e=0;e<=t.length;e++)r[e]=e;for(let a=1;a<=e.length;a++){const s=e.charCodeAt(a-1),c=Math.ceil(a>n?a-n:1),l=Math.floor(t.length>n+a?n+a:t.length);i[0]=a;let d=a;for(let e=1;e<c;e++)i[e]=o;for(let n=c;n<=l;n++){const o=e[a-1].toLowerCase()===t[n-1].toLowerCase()?r[n-1]+.1:r[n-1]+2,c=s===t.charCodeAt(n-1)?r[n-1]:Math.min(r[n]+1,i[n-1]+1,o);i[n]=c,d=Math.min(d,c)}for(let e=l+1;e<=t.length;e++)i[e]=o;if(d>n)return;const p=r;r=i,i=p}const a=r[t.length];return a>n?void 0:a}
const words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "theta", "iota", "kappa", "lambda", "omicron", "sigma"];
let hits = 0, total = 0;
for (let k = 0; k < 20000; k++) {
  const a = words[k % words.length], b = words[(k * 7) % words.length] + (k % 3 ? "" : "x");
  const r = levenshteinWithMax(a, b, Math.max(a.length * 0.34, 2) );
  if (r !== undefined) { hits++; total += r; }
}
print(hits, total.toFixed(3));
