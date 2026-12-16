// Bad Apple!!'s video on the Gate machine (plans/bad-apple.md, phase 2): the
// Gate fetches it itself, or takes an MP4 from here, and converts it. These
// are the card's calls; progress comes back in `status.bad_apple.job`.

import type { GateClient } from "./ws";

async function post(client: GateClient, path: string, init: RequestInit = {}): Promise<void> {
  const response = await fetch(`${client.httpBase}/bad-apple/${path}`, { method: "POST", ...init });
  if (!response.ok) throw new Error((await response.text()) || `The Gate refused (${response.status}).`);
}

/** Send an MP4 to the Gate, which converts it (and keeps it for the audio). */
export function uploadVideo(client: GateClient, file: File): Promise<void> {
  const title = encodeURIComponent(file.name.replace(/\.[^.]+$/, ""));
  return post(client, `upload?title=${title}`, {
    headers: { "Content-Type": file.type || "video/mp4" },
    body: file,
  });
}

/** Fetch the configured source link now. */
export const downloadVideo = (client: GateClient) => post(client, "download");

/** Stop the download, upload or conversion under way. */
export const cancelJob = (client: GateClient) => post(client, "cancel");

/** Remove the video and its audio (and stop the Gate fetching it again). */
export const removeVideo = (client: GateClient) => post(client, "remove");

/** Where the phone that starts it plays the audio from. */
export const audioUrl = (client: GateClient) =>
  client.authenticatedMediaUrl(`${client.httpBase}/media/file/bad-apple-audio`);
