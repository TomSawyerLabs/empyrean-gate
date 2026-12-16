import { expect, test } from "bun:test";
import { encodePack, PACK_HEIGHT, PACK_WIDTH } from "./badAppleImport";

// The layout `badapple::Pack::parse` reads (src-tauri/src/badapple.rs).
test("a pack carries the header, the offsets and the frames in order", () => {
  const frames = [new Uint8Array([1, 2, 3]), new Uint8Array([4, 5])];
  const pack = encodePack(" Bad Apple!! ", 30_000, frames);
  const view = new DataView(pack.buffer);
  expect(new TextDecoder().decode(pack.slice(0, 8))).toBe("EGBAPPL1");
  expect(view.getUint16(8, true)).toBe(PACK_WIDTH);
  expect(view.getUint16(10, true)).toBe(PACK_HEIGHT);
  expect(view.getUint32(12, true)).toBe(30_000);
  expect(view.getUint32(16, true)).toBe(2);
  const titleLength = view.getUint16(20, true);
  expect(new TextDecoder().decode(pack.slice(22, 22 + titleLength))).toBe("Bad Apple!!");
  const offsets = 22 + titleLength;
  expect([0, 1, 2].map((i) => view.getUint32(offsets + i * 4, true))).toEqual([0, 3, 5]);
  expect([...pack.slice(offsets + 12)]).toEqual([1, 2, 3, 4, 5]);
});

test("a long title is cut between characters, at 200 bytes or fewer", () => {
  const pack = encodePack("林".repeat(100), 30_000, [new Uint8Array([0])]);
  const length = new DataView(pack.buffer).getUint16(20, true);
  expect(length).toBeLessThanOrEqual(200);
  expect(length % 3).toBe(0);
  expect(new TextDecoder("utf-8", { fatal: true }).decode(pack.slice(22, 22 + length))).toBe("林".repeat(length / 3));
});
