// Bad Apple!! import (plans/bad-apple.md): turn an MP4 of the video into the
// frame pack the Gate stores (`src-tauri/src/badapple.rs` documents the
// layout). The footage never enters the repo; it is decoded here, on the
// Gate machine's own browser, and uploaded once.
//
// Every frame, exactly: mp4box demuxes the file and WebCodecs decodes it as
// fast as the hardware can, where `<video>` playback drops frames and seeking
// decodes from the keyframe every time.

import {
  createFile,
  MP4BoxBuffer,
  MultiBufferStream,
  type Sample,
  type Track,
  type VisualSampleEntry,
} from "mp4box";
import type { GateClient } from "./ws";

/** Matches `badapple::WIDTH` / `HEIGHT`. */
export const PACK_WIDTH = 256;
export const PACK_HEIGHT = 192;
const MAGIC = "EGBAPPL1";
/** Grey levels kept: flat areas stay flat (they deflate well), edges stay soft. */
const LEVELS = 16;
/** Matches `badapple::MAX_FRAMES`. */
const MAX_FRAMES = 18_000;

export type ImportStage = "reading" | "decoding" | "uploading";

export interface ImportProgress {
  stage: ImportStage;
  /** 0..1 within the stage. */
  fraction: number;
}

/** A demuxed video track and its samples. */
interface Demuxed {
  track: Track;
  description: Uint8Array | undefined;
  samples: Sample[];
}

function demux(bytes: ArrayBuffer): Demuxed {
  const file = createFile();
  let track: Track | undefined;
  let failure: string | undefined;
  const samples: Sample[] = [];
  file.onError = (module, message) => {
    failure = `${module}: ${message}`;
  };
  file.onReady = (info) => {
    track = info.videoTracks[0];
    if (!track) return;
    file.setExtractionOptions(track.id, undefined, { nbSamples: 1000 });
    file.start();
  };
  file.onSamples = (_id, _user, batch) => {
    samples.push(...batch);
  };
  file.appendBuffer(MP4BoxBuffer.fromArrayBuffer(bytes, 0), true);
  file.flush();
  if (failure) throw new Error(`This file could not be read as MP4 (${failure}).`);
  if (!track) throw new Error("Only MP4 video can be imported, and this is not an MP4 file with a video track.");
  if (!samples.length) throw new Error("The MP4 has a video track but no frames.");
  return { track, description: codecDescription(file.getTrackById(track.id)), samples };
}

/** The decoder configuration record (avcC, hvcC, vpcC, av1C) without its box
 *  header, as `VideoDecoderConfig.description` wants it. */
function codecDescription(trak: ReturnType<ReturnType<typeof createFile>["getTrackById"]>): Uint8Array | undefined {
  // A video track's sample entries are visual ones.
  for (const entry of trak.mdia.minf.stbl.stsd.entries as VisualSampleEntry[]) {
    const box = entry.avcC ?? entry.hvcC ?? entry.vpcC ?? entry.av1C;
    if (box) {
      // Big-endian, growing as the box is written.
      const stream = new MultiBufferStream();
      box.write(stream);
      return new Uint8Array(stream.buffer, 8);
    }
  }
  return undefined;
}

async function deflate(bytes: Uint8Array<ArrayBuffer>): Promise<Uint8Array> {
  const stream = new Blob([bytes]).stream().pipeThrough(new CompressionStream("deflate-raw"));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

/** Draw a frame at 4:3, cropped to cover, as quantized grey. */
function greyFrame(frame: VideoFrame, ctx: OffscreenCanvasRenderingContext2D): Uint8Array<ArrayBuffer> {
  const sw = frame.displayWidth;
  const sh = frame.displayHeight;
  const aspect = PACK_WIDTH / PACK_HEIGHT;
  const cw = Math.min(sw, sh * aspect);
  const ch = cw / aspect;
  ctx.drawImage(frame, (sw - cw) / 2, (sh - ch) / 2, cw, ch, 0, 0, PACK_WIDTH, PACK_HEIGHT);
  const rgba = ctx.getImageData(0, 0, PACK_WIDTH, PACK_HEIGHT).data;
  const grey = new Uint8Array(PACK_WIDTH * PACK_HEIGHT);
  const step = 255 / (LEVELS - 1);
  for (let i = 0; i < grey.length; i++) {
    const y = 0.2126 * rgba[i * 4]! + 0.7152 * rgba[i * 4 + 1]! + 0.0722 * rgba[i * 4 + 2]!;
    grey[i] = Math.round(Math.round(y / step) * step);
  }
  return grey;
}

/** Decode every frame of `bytes` (an MP4) into the Gate's frame pack. */
export async function buildPack(
  bytes: ArrayBuffer,
  title: string,
  onProgress: (p: ImportProgress) => void,
  signal: AbortSignal,
): Promise<Uint8Array> {
  if (typeof VideoDecoder === "undefined" || typeof CompressionStream === "undefined") {
    throw new Error("This browser cannot decode video frames (it needs WebCodecs). Import from the Gate machine's own window.");
  }
  const { track, description, samples } = demux(bytes);
  if (samples.length > MAX_FRAMES) {
    throw new Error(`The video has ${samples.length} frames; at most ${MAX_FRAMES} (ten minutes at 30 fps) can be imported.`);
  }
  const seconds = track.samples_duration / track.timescale;
  const fps = samples.length / seconds;
  if (!Number.isFinite(fps) || fps < 1 || fps > 120) {
    throw new Error(`The video's frame rate (${fps.toFixed(2)} fps) is not one the Gate can play.`);
  }
  const config: VideoDecoderConfig = {
    codec: track.codec,
    codedWidth: track.video?.width,
    codedHeight: track.video?.height,
    description,
    hardwareAcceleration: "prefer-hardware",
  };
  const support = await VideoDecoder.isConfigSupported(config);
  if (!support.supported) {
    throw new Error(`This browser cannot decode the video's codec (${track.codec}).`);
  }

  const canvas = new OffscreenCanvas(PACK_WIDTH, PACK_HEIGHT);
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (!ctx) throw new Error("No 2D canvas to scale frames on.");
  ctx.imageSmoothingQuality = "high";

  // Frames come out in presentation order; each is compressed on its own.
  const blobs: Promise<Uint8Array>[] = [];
  let decodeError: Error | undefined;
  const decoder = new VideoDecoder({
    output: (frame) => {
      try {
        blobs.push(deflate(greyFrame(frame, ctx)));
      } finally {
        frame.close();
      }
      onProgress({ stage: "decoding", fraction: blobs.length / samples.length });
    },
    error: (e) => {
      decodeError = new Error(`The video would not decode: ${e.message}`);
    },
  });
  decoder.configure(config);
  try {
    for (const sample of samples) {
      if (signal.aborted) throw new DOMException("Import cancelled", "AbortError");
      if (decodeError) throw decodeError;
      if (!sample.data) throw new Error(`Frame ${sample.number + 1} has no data.`);
      decoder.decode(
        new EncodedVideoChunk({
          type: sample.is_sync ? "key" : "delta",
          timestamp: (sample.cts * 1e6) / sample.timescale,
          duration: (sample.duration * 1e6) / sample.timescale,
          data: sample.data,
        }),
      );
      // Keep the decoder fed without queuing the whole file in it.
      while (decoder.decodeQueueSize > 16 && !decodeError) {
        await new Promise((resolve) => decoder.addEventListener("dequeue", resolve, { once: true }));
      }
    }
    await decoder.flush();
    if (decodeError) throw decodeError;
  } finally {
    if (decoder.state !== "closed") decoder.close();
  }
  if (blobs.length !== samples.length) {
    throw new Error(`Decoded ${blobs.length} of ${samples.length} frames.`);
  }
  return encodePack(title, Math.round(fps * 1000), await Promise.all(blobs));
}

/** The pack layout `badapple::Pack::parse` reads. */
export function encodePack(title: string, fpsMilli: number, frames: Uint8Array[]): Uint8Array {
  // At most 200 bytes, cut between characters so it stays UTF-8.
  let text = title.trim();
  let titleBytes = new TextEncoder().encode(text);
  while (titleBytes.length > 200) {
    text = [...text].slice(0, -1).join("");
    titleBytes = new TextEncoder().encode(text);
  }
  const dataBytes = frames.reduce((n, f) => n + f.length, 0);
  const header = 22 + titleBytes.length + (frames.length + 1) * 4;
  const out = new Uint8Array(header + dataBytes);
  const view = new DataView(out.buffer);
  out.set(new TextEncoder().encode(MAGIC), 0);
  view.setUint16(8, PACK_WIDTH, true);
  view.setUint16(10, PACK_HEIGHT, true);
  view.setUint32(12, fpsMilli, true);
  view.setUint32(16, frames.length, true);
  view.setUint16(20, titleBytes.length, true);
  out.set(titleBytes, 22);
  let offsetAt = 22 + titleBytes.length;
  let dataAt = header;
  let offset = 0;
  view.setUint32(offsetAt, 0, true);
  for (const frame of frames) {
    offset += frame.length;
    offsetAt += 4;
    view.setUint32(offsetAt, offset, true);
    out.set(frame, dataAt);
    dataAt += frame.length;
  }
  return out;
}

export type ImportSource = { file: File } | { url: string };

/** The whole import: read the MP4 (a file here, or a link through the Gate's
 *  media resolver), build the pack, and hand it to the Gate machine. */
export async function importVideo(
  client: GateClient,
  source: ImportSource,
  onProgress: (p: ImportProgress) => void,
  signal: AbortSignal,
): Promise<void> {
  onProgress({ stage: "reading", fraction: 0 });
  let bytes: ArrayBuffer;
  let title: string;
  if ("file" in source) {
    bytes = await source.file.arrayBuffer();
    title = source.file.name.replace(/\.[^.]+$/, "");
  } else {
    const resolved = await client.resolveMedia(source.url);
    title = resolved.title || source.url;
    bytes = await download(resolved.playbackUrl, (fraction) => onProgress({ stage: "reading", fraction }), signal);
  }
  const pack = await buildPack(bytes, title, onProgress, signal);
  onProgress({ stage: "uploading", fraction: 0 });
  const response = await fetch(`${client.httpBase}/bad-apple/video`, {
    method: "POST",
    headers: { "Content-Type": "application/octet-stream" },
    body: pack as Uint8Array<ArrayBuffer>,
    signal,
  });
  if (!response.ok) throw new Error((await response.text()) || `The Gate refused the video (${response.status}).`);
  onProgress({ stage: "uploading", fraction: 1 });
}

async function download(url: string, onFraction: (f: number) => void, signal: AbortSignal): Promise<ArrayBuffer> {
  const response = await fetch(url, { signal });
  if (!response.ok || !response.body) throw new Error(`The video download failed (${response.status}).`);
  const total = Number(response.headers.get("content-length")) || 0;
  const reader = response.body.getReader();
  const parts: Uint8Array[] = [];
  let received = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(value);
    received += value.length;
    if (total) onFraction(Math.min(1, received / total));
  }
  const out = new Uint8Array(received);
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out.buffer;
}

/** Remove the imported video from the Gate machine. */
export async function removeVideo(client: GateClient): Promise<void> {
  const response = await fetch(`${client.httpBase}/bad-apple/remove`, { method: "POST" });
  if (!response.ok) throw new Error((await response.text()) || `The Gate refused (${response.status}).`);
}
