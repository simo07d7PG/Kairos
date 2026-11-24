// Case-insensitive substring matching that treats every character as one
// unit, so Korean (and other non-ASCII) text is searched and highlighted
// correctly. Mirrors the server's search.

/** One lowercase character per original character, so positions line up. */
function fold(text: string): string[] {
  return Array.from(text, (ch) => {
    const lower = ch.toLowerCase();
    return Array.from(lower).length === 1 ? lower : ch;
  });
}

export interface Match {
  /** UTF-16 offsets into the text, as `String.slice` and DOM ranges use. */
  start: number;
  end: number;
}

/** The first match of `query` in `text` at or after UTF-16 offset `from`. */
export function findMatch(text: string, query: string, from = 0): Match | null {
  const needle = fold(query.trim());
  if (needle.length === 0) return null;
  const chars = Array.from(text);
  const folded = fold(text);
  const offsets: number[] = [];
  let at = 0;
  for (const ch of chars) {
    offsets.push(at);
    at += ch.length;
  }
  offsets.push(at);
  for (let i = 0; i + needle.length <= folded.length; i++) {
    const startOffset = offsets[i] ?? 0;
    if (startOffset < from) continue;
    let same = true;
    for (let j = 0; j < needle.length; j++) {
      if (folded[i + j] !== needle[j]) {
        same = false;
        break;
      }
    }
    if (same) return { start: startOffset, end: offsets[i + needle.length] ?? at };
  }
  return null;
}

export interface Segment {
  text: string;
  hit: boolean;
}

/** `text` cut into pieces, the matches of `query` marked, for highlighting. */
export function splitMatches(text: string, query: string): Segment[] {
  const segments: Segment[] = [];
  let position = 0;
  for (;;) {
    const match = findMatch(text, query, position);
    if (!match || match.end <= match.start) break;
    if (match.start > position) segments.push({ text: text.slice(position, match.start), hit: false });
    segments.push({ text: text.slice(match.start, match.end), hit: true });
    position = match.end;
  }
  if (position < text.length) segments.push({ text: text.slice(position), hit: false });
  return segments;
}
