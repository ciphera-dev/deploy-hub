/** `vX.Y.Z` en nombres, ou null si la forme est autre. */
function parseVersion(v: string): [number, number, number] | null {
  const m = /^v(\d{1,9})\.(\d{1,9})\.(\d{1,9})$/.exec(v);
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

/** `latest` strictement superieure a `current` (meme regle que l'anti-retrogradation de l'updater). */
export function isNewer(latest: string, current: string): boolean {
  const a = parseVersion(latest);
  const b = parseVersion(current);
  if (!a || !b) return false;
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return a[i] > b[i];
  return false;
}

/** Version au format `vX.Y.Z` (`GET /api/health` la donne sans le `v`). */
export function withV(version: string): string {
  return version.startsWith("v") ? version : `v${version}`;
}
