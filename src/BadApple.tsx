// The secret page (plans/bad-apple.md, phase 2): /#badapple, or type
// "badapple" on any keyboard. Anyone may start Bad Apple!! here. This phone
// plays the song and is the clock: it reports where its audio is (less the
// output latency) a few times a second and the array follows it. Leaving the
// page stops the run it started; a DJ playing the track takes over.

import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { useGate } from "./state";
import GateCanvas from "./GateCanvas";
import { audioUrl } from "./badAppleSource";
import { clock } from "./BadAppleCard";

/** How often this phone tells the Gate where the audio is. */
const REPORT_MS = 250;

interface Playback {
  audio: HTMLAudioElement;
  context: AudioContext;
  timer: number;
}

export default function BadApple() {
  const { client, status } = useGate();
  const ba = status?.bad_apple;
  const active = status?.game.active === "bad_apple";
  const [mine, setMine] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [position, setPosition] = useState(0);
  const playback = useRef<Playback | null>(null);
  /** Whether the Gate has said the run this phone started is on yet. */
  const seenActive = useRef(false);

  const silence = useCallback(() => {
    const p = playback.current;
    if (!p) return;
    playback.current = null;
    window.clearInterval(p.timer);
    p.audio.pause();
    p.audio.removeAttribute("src");
    void p.context.close();
    setMine(false);
  }, []);

  const start = async () => {
    setError(null);
    // Built inside the press: phones only let a page make sound from one.
    const audio = new Audio(audioUrl(client));
    audio.preload = "auto";
    const context = new AudioContext();
    context.createMediaElementSource(audio).connect(context.destination);
    try {
      await context.resume();
      await audio.play();
    } catch (e) {
      void context.close();
      const why = e instanceof Error ? ` (${e.message})` : "";
      setError(`Your phone couldn't play the song${why}. Check it isn't muted, then tap Play again.`);
      return;
    }
    client.setGameMode("bad_apple", undefined, true);
    const report = () => {
      // What the listener hears now is what left the decoder this long ago.
      const latency = (context.outputLatency || 0) + (context.baseLatency || 0);
      const ms = audio.currentTime * 1000 - latency * 1000;
      client.badAppleClock(Math.max(0, ms), !audio.paused);
      setPosition(audio.currentTime);
    };
    report();
    const timer = window.setInterval(report, REPORT_MS);
    audio.addEventListener("ended", () => silence());
    playback.current = { audio, context, timer };
    seenActive.current = false;
    setMine(true);
  };

  const stop = () => {
    silence();
    client.setGameMode(null);
  };

  // The run ended (the video did, or the operator stopped it): go quiet. Not
  // before the Gate has said it started, which takes a status beat.
  useEffect(() => {
    if (!mine) return;
    if (active) seenActive.current = true;
    else if (seenActive.current) silence();
  }, [mine, active, silence]);

  // A DJ playing the track takes the array; this phone's song would only
  // fight it.
  const deck = ba?.playing?.deck ?? null;
  useEffect(() => {
    if (mine && deck !== null) playback.current?.audio.pause();
  }, [mine, deck]);

  // Leaving the page ends what this phone started.
  useEffect(
    () => () => {
      if (playback.current) {
        silence();
        client.setGameMode(null);
      }
    },
    [client, silence],
  );

  const video = ba?.video ?? null;
  const job = ba?.job ?? null;
  let line: string;
  if (mine && deck !== null) line = "A DJ is playing Bad Apple!!; the Gate follows the DJ now.";
  else if (mine) line = `${clock(position)} of ${clock(video?.duration_secs ?? 0)} · tap where you're standing on the ring below to turn the picture toward you`;
  else if (active) line = "Bad Apple!! is already playing on the Gate.";
  else if (video) line = "Your phone plays the song; the array follows it. Turn your sound up.";
  else if (job) line = `The Gate is getting it ready${job.fraction > 0 ? ` (${Math.round(job.fraction * 100)}%)` : ""}. Ready in a moment.`;
  else line = "Bad Apple!! isn't on this Gate right now.";

  return (
    <div className="doom-page bad-apple-page">
      <section className="panel doom-start">
        <h2 className="bad-apple-title">Bad Apple!!</h2>
        <p className="bad-apple-tagline" aria-live="polite">{line}</p>
        {mine ? (
          <Button className="bad-apple-start" onPress={stop}>
            ■ Stop
          </Button>
        ) : (
          <Button className="bad-apple-start primary" isDisabled={!video || active} onPress={() => void start()}>
            ▶ Play
          </Button>
        )}
        {error && <p className="bad-apple-error">⚠ {error}</p>}
      </section>
      {active && (
        <section className="panel doom-view">
          <div className="doom-stage">
            <GateCanvas
              onTap={(angle) => {
                // "Face me": the bottom of the picture swings to this spoke.
                client.gameInput(0, [{ angle, radius: 1 }]);
              }}
            />
          </div>
        </section>
      )}
    </div>
  );
}
