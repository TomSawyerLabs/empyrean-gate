// Microphone samples to 16 kHz for the Gate's speech model. Adapted from T3
// Code's `apps/web/src/speech/pcmResampler.ts` (MIT, © 2026 T3 Tools Inc.).

export const TARGET_RATE = 16_000;

// Browsers can deliver samples slightly past ±1.
const clamp = (sample: number) => Math.max(-1, Math.min(1, sample));

/**
 * Low-pass, then downsample, keeping filter and sample phase across capture
 * blocks. Slower rates (a Bluetooth headset on its 8 kHz call profile) are
 * interpolated up instead.
 */
export class PcmResampler {
  private readonly coefficients: Float64Array;
  private readonly history: Float32Array;
  private position = 0;
  private phase = 0;
  private previous = 0;
  private readonly ratio: number;

  constructor(sampleRate: number) {
    if (!(sampleRate > 0)) throw new Error("Invalid microphone sample rate.");
    this.ratio = sampleRate / TARGET_RATE;
    // The first interpolated sample lands on the first input sample.
    if (this.ratio < 1) this.phase = 1;
    this.coefficients = new Float64Array(sampleRate <= TARGET_RATE ? 1 : 63);
    this.history = new Float32Array(this.coefficients.length);
    const middle = (this.coefficients.length - 1) / 2;
    const cutoff = 7_200 / sampleRate;
    let sum = 0;
    for (let i = 0; i < this.coefficients.length; i++) {
      const x = i - middle;
      const sinc = x === 0 ? 2 * cutoff : Math.sin(2 * Math.PI * cutoff * x) / (Math.PI * x);
      const window = middle === 0 ? 1 : 0.54 - 0.46 * Math.cos((Math.PI * i) / middle);
      this.coefficients[i] = sinc * window;
      sum += this.coefficients[i]!;
    }
    for (let i = 0; i < this.coefficients.length; i++) this.coefficients[i]! /= sum;
  }

  push(samples: Float32Array): Float32Array {
    const output: number[] = [];
    if (this.ratio < 1) {
      for (const sample of samples) {
        for (; this.phase <= 1; this.phase += this.ratio)
          output.push(clamp(this.previous + (sample - this.previous) * this.phase));
        this.phase -= 1;
        this.previous = sample;
      }
      return Float32Array.from(output);
    }
    for (const sample of samples) {
      this.history[this.position] = sample;
      this.phase += 1;
      if (this.phase >= this.ratio) {
        this.phase -= this.ratio;
        let value = 0;
        for (let tap = 0; tap < this.coefficients.length; tap++) {
          const index = (this.position - tap + this.history.length) % this.history.length;
          value += this.history[index]! * this.coefficients[tap]!;
        }
        output.push(clamp(value));
      }
      this.position = (this.position + 1) % this.history.length;
    }
    return Float32Array.from(output);
  }

  flush(): Float32Array {
    return this.coefficients.length === 1 ? new Float32Array() : this.push(new Float32Array(this.history.length - 1));
  }
}

/** 16 kHz float samples as the Gate takes them: base64 of 16-bit LE. */
export function encodeClip(pcm: Float32Array): string {
  const bytes = new Uint8Array(pcm.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < pcm.length; i++) {
    const s = Math.max(-1, Math.min(1, pcm[i]!));
    view.setInt16(i * 2, Math.round(s < 0 ? s * 32768 : s * 32767), true);
  }
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}
