// Controller list entries. Only an IPv4 address means anything now: it pins that
// controller's spokes. Everything else is routed automatically from what the
// PixLites themselves are set up to receive; MAC addresses (v0.17–v0.19) and junk
// are flagged as ignored. Mirrors `parse_entry` in src-tauri/src/addressing.rs.

export type EntryKind = "empty" | "ip" | "mac" | "invalid";

const IPV4 = /^(25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(\.(25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)){3}$/;

/** Twelve hex digits in any of the usual spellings, or null. */
function macDigits(text: string): string | null {
  const t = text.trim();
  if (/^[0-9a-f]{2}([:-])[0-9a-f]{2}(\1[0-9a-f]{2}){4}$/i.test(t)) return t.replace(/[:-]/g, "");
  if (/^[0-9a-f]{4}\.[0-9a-f]{4}\.[0-9a-f]{4}$/i.test(t)) return t.replace(/\./g, "");
  if (/^[0-9a-f]{12}$/i.test(t)) return t;
  return null;
}

export function entryKind(entry: string): EntryKind {
  const t = entry.trim();
  if (!t) return "empty";
  if (IPV4.test(t)) return "ip";
  if (macDigits(t)) return "mac";
  return "invalid";
}

/**
 * Text area → controller list. Blank lines in the middle are kept: a controller's
 * position is what assigns its spokes, so an IP on line 3 must stay on line 3.
 * Trailing blank lines are dropped.
 */
export function parseControllerList(text: string): string[] {
  const lines = text.split("\n").map((s) => s.trim());
  while (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
  return lines;
}
