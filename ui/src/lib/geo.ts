/** Mercator, cropped to the inhabited latitudes. Units are those of the map's viewBox. */
export const WIDTH = 1000;
const TOP = 76;
const BOTTOM = -54;
const merc = (lat: number) => Math.log(Math.tan(Math.PI / 4 + (lat * Math.PI) / 360));
const K = WIDTH / (2 * Math.PI);
export const HEIGHT = Math.round((merc(TOP) - merc(BOTTOM)) * K);

export function project(lon: number, lat: number): [number, number] {
  const l = Math.max(-85, Math.min(85, lat));
  return [((lon + 180) / 360) * WIDTH, (merc(TOP) - merc(l)) * K];
}
