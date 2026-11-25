// Small per-viewer conveniences kept in localStorage. Storage can be blocked
// or throw (private windows), so every access is wrapped and optional.

export const KEYS = {
  /** `light` or `dark`; absent follows the system. */
  theme: "kairos.theme",
} as const;

export function readStored(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function writeStored(key: string, value: string | null): void {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // Not essential.
  }
}
