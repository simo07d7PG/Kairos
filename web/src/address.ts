// How Kairos addresses the owner ("대표님" unless he set another word in 앱과 알림 › 부르는 말),
// and the Korean particles that follow it: 이/가, 은/는, 을/를 and the rest depend on whether
// the word ends in a closing consonant (받침), so "호영님이" but "민수 씨가".

import { createContext, useContext } from "react";

export const DEFAULT_ADDRESS = "대표님";

/** The form of address the screens use, from `/api/info`. */
export const AddressContext = createContext<string>(DEFAULT_ADDRESS);

export function useAddress(): string {
  return useContext(AddressContext);
}

/** After a consonant / after a vowel. */
export type Particle = "이/가" | "은/는" | "을/를" | "과/와" | "으로/로" | "이라고/라고" | "이에요/예요" | "아/야";

const HANGUL_FIRST = 0xac00;
const HANGUL_LAST = 0xd7a3;
/** The 받침 ㄹ: "로" follows it as it follows a vowel. */
const RIEUL = 8;
/** How each digit is read in Sino-Korean: 영, 일, 이, 삼, 사, 오, 육, 칠, 팔, 구. */
const DIGIT_CODA: Record<string, "none" | "rieul" | "other"> = {
  "0": "other",
  "1": "rieul",
  "2": "none",
  "3": "other",
  "4": "none",
  "5": "none",
  "6": "other",
  "7": "rieul",
  "8": "rieul",
  "9": "none",
};

/**
 * How `word` ends: no closing consonant, ㄹ, another one, or not known (a Latin word whose
 * reading is a guess). Trailing spaces, punctuation and closing brackets are skipped.
 */
export function codaOf(word: string): "none" | "rieul" | "other" | "unknown" {
  const chars = Array.from(word.trim());
  for (let index = chars.length - 1; index >= 0; index -= 1) {
    const char = chars[index]!;
    const code = char.codePointAt(0) ?? 0;
    if (code >= HANGUL_FIRST && code <= HANGUL_LAST) {
      const final = (code - HANGUL_FIRST) % 28;
      return final === 0 ? "none" : final === RIEUL ? "rieul" : "other";
    }
    if (/\d/.test(char)) return DIGIT_CODA[char] ?? "unknown";
    if (/[a-z]/i.test(char)) {
      const tail = chars
        .slice(Math.max(0, index - 1), index + 1)
        .join("")
        .toLowerCase();
      if (tail.endsWith("l")) return "rieul";
      if (/[mn]$/.test(tail) || tail === "ng") return "other";
      return "unknown";
    }
    // Punctuation, spaces, brackets: look further back.
  }
  return "unknown";
}

/** Just the particle for `word`; both forms, as "(이)가", when the ending is not known. */
export function particle(word: string, pair: Particle): string {
  const [afterConsonant = "", afterVowel = ""] = pair.split("/");
  const coda = codaOf(word);
  if (coda === "unknown") {
    // "(이)가", "(으)로": the part only a consonant takes, in brackets.
    if (afterConsonant.endsWith(afterVowel)) return `(${afterConsonant.slice(0, afterConsonant.length - afterVowel.length)})${afterVowel}`;
    return `${afterConsonant}(${afterVowel})`;
  }
  if (coda === "none") return afterVowel;
  if (coda === "rieul" && pair === "으로/로") return afterVowel;
  return afterConsonant;
}

/** `word` with its particle: josa("호영님", "이/가") → "호영님이". */
export function josa(word: string, pair: Particle): string {
  return `${word}${particle(word, pair)}`;
}
