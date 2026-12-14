// Recording a request for the Agents drawer: the mic through an AudioWorklet
// to 16 kHz mono, until the operator taps again, stops talking, or a minute
// passes. The Gate machine turns it into text (src-tauri/src/speech).

import workletUrl from "./pcmWorklet.ts?worker&url";

/** The longest clip the Gate takes. */
export const MAX_SECONDS = 60;
/** Quiet this long after speech ends the recording. */
const SILENCE_SECONDS = 1.6;
/** Levels (0–1, from the worklet) above this are someone talking. */
const SPEAKING = 0.08;

/** The browser lets a page use the mic only over HTTPS or on this machine. */
export function micAvailable(): boolean {
  return (
    window.isSecureContext &&
    typeof navigator.mediaDevices?.getUserMedia === "function" &&
    typeof AudioWorkletNode !== "undefined"
  );
}

export type Recording = {
  /** End it and get the samples. */
  stop: () => Promise<Float32Array>;
  /** End it and throw the samples away. */
  cancel: () => void;
};

export async function record(on: { level: (level: number) => void; done: () => void }): Promise<Recording> {
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true },
  });
  const context = new AudioContext();
  const close = () => {
    stream.getTracks().forEach((t) => t.stop());
    void context.close();
  };
  let node: AudioWorkletNode;
  try {
    await context.audioWorklet.addModule(workletUrl);
    node = new AudioWorkletNode(context, "empyrean-pcm-capture", { channelCount: 1 });
    context.createMediaStreamSource(stream).connect(node);
    // The processor outputs silence; connecting it keeps the graph running.
    node.connect(context.destination);
    await context.resume();
  } catch (error) {
    close();
    throw error;
  }

  const chunks: Float32Array[] = [];
  let samples = 0;
  let spoke = false;
  let quietSince = 0;
  let ended = false;
  let finish: ((pcm: Float32Array) => void) | undefined;
  const started = performance.now();

  node.port.onmessage = ({ data }: MessageEvent<Float32Array | number | "stopped">) => {
    if (data === "stopped") {
      const pcm = new Float32Array(samples);
      let at = 0;
      for (const c of chunks) {
        pcm.set(c, at);
        at += c.length;
      }
      close();
      finish?.(pcm);
      return;
    }
    if (typeof data === "number") {
      on.level(data);
      const now = performance.now();
      if (data > SPEAKING) {
        spoke = true;
        quietSince = now;
      }
      const silent = spoke && now - quietSince > SILENCE_SECONDS * 1000;
      if (!ended && (silent || now - started > MAX_SECONDS * 1000)) {
        ended = true;
        on.done();
      }
      return;
    }
    chunks.push(data);
    samples += data.length;
  };

  const end = () => {
    ended = true;
    node.port.postMessage("stop");
  };
  return {
    stop: () =>
      new Promise((resolve) => {
        finish = resolve;
        end();
      }),
    cancel: () => {
      finish = undefined;
      end();
    },
  };
}
