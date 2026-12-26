/** Regenerates src/assets/world.json from Natural Earth (public domain) country outlines, in Mercator like a sea chart. */
import { feature, mesh } from "topojson-client";
import { presimplify, simplify, quantile } from "topojson-simplify";
import world from "world-atlas/countries-50m.json";
import land from "world-atlas/land-50m.json";
import { project, WIDTH, HEIGHT } from "../src/lib/geo";

/** Outlines crossing the date line continue past the map's edge, and are drawn again on the other side. */
const unwrap = (line: number[][]) => {
  let shift = 0;
  let prev = line[0][0];
  const out = line.map(([lon, lat]) => {
    if (lon - prev > 180) shift -= 360;
    if (lon - prev < -180) shift += 360;
    prev = lon;
    return [lon + shift, lat];
  });
  const lo = Math.min(...out.map((p) => p[0]));
  const hi = Math.max(...out.map((p) => p[0]));
  const at = (d: number) => out.map(([lon, lat]) => [lon + d, lat]);
  return [out, ...(lo < -180 ? [at(360)] : []), ...(hi > 180 ? [at(-360)] : [])];
};
const path = (lines: number[][][], close: boolean) =>
  lines
    .flatMap(unwrap)
    .map((line) => {
      const pts: [number, number][] = [];
      for (const [lon, lat] of line) {
        const [x, y] = project(lon, Math.max(-60, Math.min(80, lat))).map((v) => Math.round(v * 2) / 2);
        const last = pts.at(-1);
        if (!last || last[0] !== x || last[1] !== y) pts.push([x, y]);
      }
      if (pts.length < (close ? 4 : 2)) return "";
      const n = (v: number) => (v < 0 ? "" : " ") + String(v).replace(/^(-?)0\./, "$1.");
      let [px, py] = pts[0];
      let d = `M${px} ${py}l`;
      for (const [x, y] of close ? pts.slice(1, -1) : pts.slice(1)) {
        d += n(x - px) + n(y - py);
        [px, py] = [x, y];
      }
      return d.replace("l ", "l") + (close ? "z" : "");
    })
    .join("");

const slim = (t: any, p: number) => {
  const s = presimplify(t);
  return simplify(s, quantile(s, p));
};
const l = slim(land, 0.09);
const w = slim(world, 0.022);
const shape: any = feature(l, l.objects.land);
const geoms = shape.type === "FeatureCollection" ? shape.features.map((f: any) => f.geometry) : [shape.geometry];
const rings = geoms.flatMap((g: any) => (g.type === "Polygon" ? g.coordinates : g.coordinates.flat())).filter((r: number[][]) => r.some((p) => p[1] > -58) && r.length > 5);
const borders: any = mesh(w, w.objects.countries, (a: any, b: any) => a !== b);
const out = JSON.stringify({ land: path(rings, true), borders: path(borders.coordinates, false) });
await Bun.write(new URL("../src/assets/world.json", import.meta.url), out);
console.log(`${WIDTH}×${HEIGHT}, ${(out.length / 1024).toFixed(1)} KB`);
