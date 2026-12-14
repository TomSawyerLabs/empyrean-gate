import { describe, expect, test } from "bun:test";
import { encodeClip, PcmResampler, TARGET_RATE } from "./pcmResampler";

describe("PcmResampler", () => {
  test("48 kHz comes out at 16 kHz, a tone kept and its level too", () => {
    const rate = 48_000;
    const input = Float32Array.from({ length: rate }, (_, i) => 0.5 * Math.sin((2 * Math.PI * 440 * i) / rate));
    const r = new PcmResampler(rate);
    const out = [...r.push(input.subarray(0, 20_000)), ...r.push(input.subarray(20_000)), ...r.flush()];
    expect(Math.abs(out.length - TARGET_RATE)).toBeLessThan(64);
    const peak = Math.max(...out.slice(1000, 15_000).map(Math.abs));
    expect(peak).toBeGreaterThan(0.45);
    expect(peak).toBeLessThan(0.55);
  });

  test("8 kHz is interpolated up to 16 kHz", () => {
    const out = new PcmResampler(8_000).push(new Float32Array(8_000).fill(0.25));
    expect(Math.abs(out.length - TARGET_RATE)).toBeLessThan(4);
    expect(out[out.length - 1]).toBeCloseTo(0.25);
  });
});

test("a clip is base64 of 16-bit little-endian samples", () => {
  const bytes = Uint8Array.from(atob(encodeClip(Float32Array.from([0, 0.5, -1, 2]))), (c) => c.charCodeAt(0));
  const view = new DataView(bytes.buffer);
  expect([0, 2, 4, 6].map((i) => view.getInt16(i, true))).toEqual([0, 16384, -32768, 32767]);
});
