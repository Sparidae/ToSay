export type DiffOp = "equal" | "delete" | "insert";

export interface DiffSegment {
  op: DiffOp;
  text: string;
}

/**
 * Tokenizes mixed Chinese + English coding speech cleanly:
 * - Contiguous ASCII identifiers / words / numbers stay grouped (e.g. "tokio::spawn", "SQLite")
 * - CJK characters, punctuation, and whitespace become individual tokens for granular diffing.
 */
function tokenizeMixedText(input: string): string[] {
  if (!input) return [];
  const tokens: string[] = [];
  const pattern = /[A-Za-z0-9_./:+-]+|\s+|./gu;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(input)) !== null) {
    tokens.push(match[0]);
  }
  return tokens;
}

/**
 * Computes a clean token/character diff between raw ASR text and polished text.
 * Uses LCS with an upper-bound guard so very long texts stay instant.
 */
export function computeTextDiff(rawText: string, finalText: string): DiffSegment[] {
  if (rawText === finalText) {
    return rawText ? [{ op: "equal", text: rawText }] : [];
  }
  if (!rawText) return [{ op: "insert", text: finalText }];
  if (!finalText) return [{ op: "delete", text: rawText }];

  const a = tokenizeMixedText(rawText);
  const b = tokenizeMixedText(finalText);

  // Strip common prefix and suffix to keep DP matrix tiny
  let prefixLen = 0;
  const minLen = Math.min(a.length, b.length);
  while (prefixLen < minLen && a[prefixLen] === b[prefixLen]) {
    prefixLen++;
  }

  let suffixLen = 0;
  while (
    suffixLen < minLen - prefixLen &&
    a[a.length - 1 - suffixLen] === b[b.length - 1 - suffixLen]
  ) {
    suffixLen++;
  }

  const midA = a.slice(prefixLen, a.length - suffixLen);
  const midB = b.slice(prefixLen, b.length - suffixLen);

  const rawSegments: DiffSegment[] = [];
  if (prefixLen > 0) {
    rawSegments.push({ op: "equal", text: a.slice(0, prefixLen).join("") });
  }

  if (midA.length * midB.length > 250_000) {
    // Extremely large fallback: show block replacement cleanly
    if (midA.length > 0) {
      rawSegments.push({ op: "delete", text: midA.join("") });
    }
    if (midB.length > 0) {
      rawSegments.push({ op: "insert", text: midB.join("") });
    }
  } else {
    const m = midA.length;
    const n = midB.length;
    const dp = new Uint32Array((m + 1) * (n + 1));
    const width = n + 1;

    for (let i = m - 1; i >= 0; i--) {
      for (let j = n - 1; j >= 0; j--) {
        if (midA[i] === midB[j]) {
          dp[i * width + j] = dp[(i + 1) * width + (j + 1)] + 1;
        } else {
          const down = dp[(i + 1) * width + j];
          const right = dp[i * width + (j + 1)];
          dp[i * width + j] = down >= right ? down : right;
        }
      }
    }

    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (midA[i] === midB[j]) {
        rawSegments.push({ op: "equal", text: midA[i] });
        i++;
        j++;
      } else if (dp[(i + 1) * width + j] >= dp[i * width + (j + 1)]) {
        rawSegments.push({ op: "delete", text: midA[i] });
        i++;
      } else {
        rawSegments.push({ op: "insert", text: midB[j] });
        j++;
      }
    }
    while (i < m) {
      rawSegments.push({ op: "delete", text: midA[i++] });
    }
    while (j < n) {
      rawSegments.push({ op: "insert", text: midB[j++] });
    }
  }

  if (suffixLen > 0) {
    rawSegments.push({
      op: "equal",
      text: a.slice(a.length - suffixLen).join(""),
    });
  }

  // Merge adjacent segments of the same op
  const merged: DiffSegment[] = [];
  for (const seg of rawSegments) {
    if (!seg.text) continue;
    const prev = merged[merged.length - 1];
    if (prev && prev.op === seg.op) {
      prev.text += seg.text;
    } else {
      merged.push({ ...seg });
    }
  }

  return merged;
}

export function summarizeDiffStats(segments: DiffSegment[]): {
  removedChars: number;
  addedChars: number;
  changed: boolean;
} {
  let removedChars = 0;
  let addedChars = 0;
  for (const seg of segments) {
    if (seg.op === "delete") removedChars += seg.text.length;
    if (seg.op === "insert") addedChars += seg.text.length;
  }
  return {
    removedChars,
    addedChars,
    changed: removedChars > 0 || addedChars > 0,
  };
}
