// Generates differential cases for vulcan-core's frontmatter_yaml port:
// random frontmatter-like JSON values serialized by eemeli/yaml with the
// options Obsidian passes to stringify.
const Y = require("yaml");
let seed = 20261220;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const pool = ["a","b","Z"," "," ","\t","\n","\n",":","#","-","?","\"","'","[","]","{","}",",","&","*","!","|",">","%","@","`",".","0","1","9","e","E","+","~","ü","😀","\r","\u0001","x","---","...","[[Karte A]]","null","true","yes","0x1F","1e3"];
const str = () => { let n = Math.floor(rnd()*7); let s=""; for (let i=0;i<n;i++) s+=pick(pool); return s; };
const num = () => pick([0, 1, -1, 40, 12.5, 1e21, 1e-7, 0.1, 123456789.25, -3.75, 2**40, 1.5e300]);
const val = (d) => {
  const r = rnd();
  if (d > 2 || r < 0.45) return str();
  if (r < 0.55) return num();
  if (r < 0.6) return pick([true, false, null]);
  if (r < 0.8) { const n = Math.floor(rnd()*4); return Array.from({length:n}, () => val(d+1)); }
  return obj(d+1);
};
const obj = (d) => { const o = {}; const n = Math.floor(rnd()*5); for (let i=0;i<n;i++) o[rnd()<0.1 ? String(Math.floor(rnd()*20)) : str()] = val(d); return o; };
const cases = [];
for (let i = 0; i < 600; i++) {
  const o = obj(0); if (Object.keys(o).length === 0) o.k = val(1);
  cases.push({ json: JSON.stringify(o), yaml: Y.stringify(o, null, { nullStr: "", lineWidth: 0, aliasDuplicateObjects: false }) });
}
process.stdout.write(JSON.stringify(cases, null, 1) + "\n");
