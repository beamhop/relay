/** QR codes (byte mode, error correction M, up to version 20: 666 bytes), so secrets and invites never leave the page. */
const ECC = [10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26];
const BLOCKS = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16];

const mul = (x: number, y: number) => {
  let z = 0;
  for (let i = 7; i >= 0; i--) z = ((z << 1) ^ ((z >>> 7) * 0x11d)) ^ (((y >>> i) & 1) * x);
  return z;
};
/** Reed–Solomon remainder of `data` for `n` error correction bytes. */
function remainder(data: number[], n: number): number[] {
  const gen = Array<number>(n).fill(0);
  gen[n - 1] = 1;
  for (let i = 0, root = 1; i < n; i++, root = mul(root, 2)) for (let j = 0; j < n; j++) gen[j] = mul(gen[j], root) ^ (gen[j + 1] ?? 0);
  const out = Array<number>(n).fill(0);
  for (const b of data) {
    const f = b ^ out.shift()!;
    out.push(0);
    gen.forEach((g, i) => (out[i] ^= mul(g, f)));
  }
  return out;
}
/** Codewords that fit besides the fixed patterns. */
function capacity(v: number): number {
  let bits = (16 * v + 128) * v + 64;
  if (v >= 2) {
    const n = Math.floor(v / 7) + 2;
    bits -= (25 * n - 10) * n - 55;
    if (v >= 7) bits -= 36;
  }
  return bits >> 3;
}
const MASKS: ((x: number, y: number) => boolean)[] = [
  (x, y) => (x + y) % 2 === 0,
  (_, y) => y % 2 === 0,
  (x) => x % 3 === 0,
  (x, y) => (x + y) % 3 === 0,
  (x, y) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0,
  (x, y) => ((x * y) % 2) + ((x * y) % 3) === 0,
  (x, y) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0,
  (x, y) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
];

export function qr(text: string): boolean[][] {
  const input = [...new TextEncoder().encode(text)];
  let v = 1;
  const room = (v: number) => capacity(v) - ECC[v - 1] * BLOCKS[v - 1];
  while (v <= 20 && input.length + (v < 10 ? 2 : 3) > room(v)) v++;
  if (v > 20) throw new Error("Too long for a QR code");

  // mode, length, data, terminator, padding
  const bits: number[] = [];
  const push = (val: number, n: number) => {
    for (let i = n - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  };
  push(4, 4);
  push(input.length, v < 10 ? 8 : 16);
  input.forEach((b) => push(b, 8));
  push(0, Math.min(4, room(v) * 8 - bits.length));
  while (bits.length % 8) bits.push(0);
  const data: number[] = [];
  for (let i = 0; i < bits.length; i += 8) data.push(parseInt(bits.slice(i, i + 8).join(""), 2));
  for (let p = 0xec; data.length < room(v); p ^= 0xfd) data.push(p);

  // split into blocks and interleave
  const n = BLOCKS[v - 1];
  const small = Math.floor(room(v) / n);
  const longFrom = n - (room(v) % n);
  const blocks: number[][] = [];
  for (let i = 0, k = 0; i < n; i++) blocks.push(data.slice(k, (k += small + (i >= longFrom ? 1 : 0))));
  const ecc = blocks.map((b) => remainder(b, ECC[v - 1]));
  const words: number[] = [];
  for (let i = 0; i <= small; i++) for (const b of blocks) if (i < b.length) words.push(b[i]);
  for (let i = 0; i < ECC[v - 1]; i++) for (const b of ecc) words.push(b[i]);

  const size = 17 + 4 * v;
  const grid = Array.from({ length: size }, () => Array<boolean>(size).fill(false));
  const fixed = grid.map((r) => r.slice());
  const set = (x: number, y: number, on: boolean) => {
    if (x < 0 || y < 0 || x >= size || y >= size) return;
    grid[y][x] = on;
    fixed[y][x] = true;
  };
  for (let i = 0; i < size; i++) {
    set(6, i, i % 2 === 0);
    set(i, 6, i % 2 === 0);
  }
  for (const [cx, cy] of [[3, 3], [size - 4, 3], [3, size - 4]])
    for (let dy = -4; dy <= 4; dy++)
      for (let dx = -4; dx <= 4; dx++) {
        const d = Math.max(Math.abs(dx), Math.abs(dy));
        set(cx + dx, cy + dy, d !== 2 && d !== 4);
      }
  if (v > 1) {
    const count = Math.floor(v / 7) + 2;
    const step = Math.floor((v * 8 + count * 3 + 5) / (count * 4 - 4)) * 2;
    const pos = [6, ...Array.from({ length: count - 1 }, (_, i) => size - 7 - (count - 2 - i) * step)];
    pos.forEach((x, i) =>
      pos.forEach((y, j) => {
        if ((!i && !j) || (!i && j === count - 1) || (i === count - 1 && !j)) return;
        for (let dy = -2; dy <= 2; dy++) for (let dx = -2; dx <= 2; dx++) set(x + dx, y + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
      }),
    );
  }
  const format = (mask: number) => {
    let rem = mask; // level M is 00
    for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
    const f = ((mask << 10) | rem) ^ 0x5412;
    const bit = (i: number) => ((f >>> i) & 1) === 1;
    for (let i = 0; i <= 5; i++) set(8, i, bit(i));
    set(8, 7, bit(6));
    set(8, 8, bit(7));
    set(7, 8, bit(8));
    for (let i = 9; i < 15; i++) set(14 - i, 8, bit(i));
    for (let i = 0; i < 8; i++) set(size - 1 - i, 8, bit(i));
    for (let i = 8; i < 15; i++) set(8, size - 15 + i, bit(i));
    set(8, size - 8, true);
  };
  format(0);
  if (v >= 7) {
    let rem = v;
    for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
    const f = (v << 12) | rem;
    for (let i = 0; i < 18; i++) {
      const [a, b] = [size - 11 + (i % 3), Math.floor(i / 3)];
      set(a, b, ((f >>> i) & 1) === 1);
      set(b, a, ((f >>> i) & 1) === 1);
    }
  }
  let i = 0;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let k = 0; k < size; k++)
      for (const x of [right, right - 1]) {
        const y = ((right + 1) & 2) === 0 ? size - 1 - k : k;
        if (!fixed[y][x] && i < words.length * 8) {
          grid[y][x] = ((words[i >> 3] >>> (7 - (i & 7))) & 1) === 1;
          i++;
        }
      }
  }
  const flip = (m: number) => {
    for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) if (!fixed[y][x] && MASKS[m](x, y)) grid[y][x] = !grid[y][x];
  };
  let best = 0;
  let low = Infinity;
  for (let m = 0; m < 8; m++) {
    flip(m);
    format(m);
    const p = penalty(grid);
    if (p < low) [low, best] = [p, m];
    flip(m);
  }
  flip(best);
  format(best);
  return grid;
}

function penalty(g: boolean[][]): number {
  const n = g.length;
  let p = 0;
  let dark = 0;
  for (const at of [(a: number, b: number) => g[a][b], (a: number, b: number) => g[b][a]])
    for (let a = 0; a < n; a++) {
      let run = 0;
      let line = "";
      for (let b = 0; b < n; b++) {
        run = b && at(a, b) === at(a, b - 1) ? run + 1 : 1;
        if (run === 5) p += 3;
        else if (run > 5) p++;
        line += at(a, b) ? "1" : "0";
      }
      p += 40 * ((line.match(/(?=10111010000)/g)?.length ?? 0) + (line.match(/(?=00001011101)/g)?.length ?? 0));
    }
  for (let y = 0; y < n; y++)
    for (let x = 0; x < n; x++) {
      if (g[y][x]) dark++;
      if (x && y && g[y][x] === g[y - 1][x] && g[y][x] === g[y][x - 1] && g[y][x] === g[y - 1][x - 1]) p += 3;
    }
  return p + Math.floor(Math.abs((dark * 20) / (n * n) - 10)) * 10;
}
