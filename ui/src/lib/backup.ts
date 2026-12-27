/** What a backup says about itself, read in the browser before anything is sent. */
export interface BackupHeader { version: string; createdAt: number; relay: string; name: string; url: string | null; events: number; files: number; fileBytes: number; storage: "disk" | "s3"; place: string; salt: string | null }
const MAGIC = "beamhop backup ";
export async function readHeader(f: Blob): Promise<BackupHeader> {
  const text = new TextDecoder().decode(await f.slice(0, 64 * 1024).arrayBuffer());
  if (!text.startsWith(MAGIC)) throw new Error("This isn’t a beamhop backup.");
  if (!text.startsWith(`${MAGIC}1\n`)) throw new Error("This backup was made by a newer version. Update beamhop on this server first.");
  const [, head] = text.split("\n", 2);
  try {
    return JSON.parse(head) as BackupHeader;
  } catch {
    throw new Error("This backup is damaged.");
  }
}
