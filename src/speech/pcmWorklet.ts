// The AudioWorklet that records the mic for the Agents drawer: mono, 16 kHz,
// posted in half-second blocks, with a level (0–1) twenty times a second for
// the meter and the silence stop. Adapted from T3 Code's
// `apps/web/src/speech/pcmWorklet.ts` (MIT, © 2026 T3 Tools Inc.).

import { PcmResampler } from "./pcmResampler";

declare const sampleRate: number;
declare class AudioWorkletProcessor {
  readonly port: MessagePort;
}
declare function registerProcessor(name: string, processor: typeof AudioWorkletProcessor): void;

class PcmCaptureProcessor extends AudioWorkletProcessor {
  private readonly resampler = new PcmResampler(sampleRate);
  private chunk = new Float32Array(8_000);
  private length = 0;
  private recording = true;
  private levelSamples = 0;
  private levelEnergy = 0;

  constructor() {
    super();
    this.port.onmessage = ({ data }) => {
      if (data !== "stop" || !this.recording) return;
      this.recording = false;
      this.append(this.resampler.flush());
      if (this.length) this.publish();
      this.port.postMessage("stopped");
    };
  }

  private publish() {
    const pcm = this.chunk.slice(0, this.length);
    this.port.postMessage(pcm, [pcm.buffer]);
    this.length = 0;
  }

  private append(pcm: Float32Array) {
    for (const sample of pcm) {
      this.chunk[this.length++] = sample;
      if (this.length === this.chunk.length) this.publish();
    }
  }

  process(inputs: Float32Array[][]): boolean {
    if (!this.recording) return true;
    const channels = inputs[0];
    if (!channels?.[0]) return true;
    const mono = new Float32Array(channels[0].length);
    for (const channel of channels) for (let i = 0; i < mono.length; i++) mono[i]! += channel[i]! / channels.length;
    for (const sample of mono) {
      this.levelEnergy += sample * sample;
      this.levelSamples++;
      if (this.levelSamples >= sampleRate / 20) {
        this.port.postMessage(Math.min(1, Math.sqrt(this.levelEnergy / this.levelSamples) * 4));
        this.levelEnergy = 0;
        this.levelSamples = 0;
      }
    }
    this.append(this.resampler.push(mono));
    return true;
  }
}

registerProcessor("empyrean-pcm-capture", PcmCaptureProcessor);
