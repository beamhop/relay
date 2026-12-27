import { expect, test } from "vitest";
import { readHeader } from "../src/lib/backup";

test("backup headers", async () => {
  const h = { name: "R", events: 5, salt: null };
  expect(await readHeader(new Blob([`beamhop backup 1\n${JSON.stringify(h)}\n`, new Uint8Array([0, 255, 10])]))).toEqual(h);
  await expect(readHeader(new Blob(["beamhop backup 2\n{}\n"]))).rejects.toThrow("newer");
  await expect(readHeader(new Blob(["beamhop backup 1\n{\n"]))).rejects.toThrow("damaged");
  await expect(readHeader(new Blob(["PK"]))).rejects.toThrow("isn’t");
});
