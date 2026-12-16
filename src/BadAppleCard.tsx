// Bad Apple!! on the Games tab (plans/bad-apple.md): import the video (it is
// never shipped; the Gate machine's browser decodes it once), start or stop
// the takeover, and set how it follows the decks and looks on the ring.
// Gate machine only, like starting a game: the backend refuses the rest.

import { useRef, useState } from "react";
import {
  Button,
  FileTrigger,
  Input,
  Label,
  NumberField,
  ProgressBar,
  SwitchButton,
  SwitchField,
  Text,
  TextField,
  ToggleButton,
  ToggleButtonGroup,
} from "react-aria-components";
import { useGate } from "./state";
import { importVideo, removeVideo, type ImportProgress, type ImportSource } from "./badAppleImport";
import type { BadAppleConfig } from "./types";

const TINTS: { id: string; label: string; hue: number }[] = [
  { id: "white", label: "White", hue: -1 },
  { id: "red", label: "Red", hue: 0 },
  { id: "amber", label: "Amber", hue: 0.08 },
  { id: "green", label: "Green", hue: 0.33 },
  { id: "cyan", label: "Cyan", hue: 0.5 },
  { id: "blue", label: "Blue", hue: 0.64 },
  { id: "violet", label: "Violet", hue: 0.78 },
];

const STAGES: Record<ImportProgress["stage"], string> = {
  reading: "Reading video",
  decoding: "Decoding frames",
  uploading: "Saving to the Gate",
};

function clock(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

function tintOf(hue: number): string {
  if (hue < 0) return "white";
  return TINTS.reduce((best, t) => (t.hue >= 0 && Math.abs(t.hue - hue) < Math.abs(best.hue - hue) ? t : best), TINTS[1]!).id;
}

export default function BadAppleCard() {
  const { client, config, status } = useGate();
  const ba = status?.bad_apple;
  const active = status?.game.active === "bad_apple";
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [link, setLink] = useState("");
  const [confirmRemove, setConfirmRemove] = useState(false);
  const abort = useRef<AbortController | null>(null);

  if (!config || !ba) return null;
  const cfg = config.bad_apple;
  const set = (patch: Partial<BadAppleConfig>) => client.setConfig({ ...config, bad_apple: { ...cfg, ...patch } });

  const run = async (source: ImportSource) => {
    const controller = new AbortController();
    abort.current = controller;
    setError(null);
    setProgress({ stage: "reading", fraction: 0 });
    try {
      await importVideo(client, source, setProgress, controller.signal);
      setLink("");
    } catch (e) {
      if (!controller.signal.aborted) setError(e instanceof Error ? e.message : String(e));
    } finally {
      abort.current = null;
      setProgress(null);
    }
  };

  const video = ba.video;
  const playing = ba.playing;
  let state: string;
  if (playing) {
    const at = `${clock(playing.position_secs)} of ${clock(video?.duration_secs ?? 0)}`;
    state = playing.deck === null
      ? `Playing on its own · ${at}`
      : playing.paused
        ? `Deck ${playing.deck} paused · holding its frame · ${at}`
        : `Following deck ${playing.deck} · ${at}`;
  } else if (ba.deck !== null && ba.dismissed) {
    state = `Stopped here while deck ${ba.deck} plays it; back when no deck is on the track.`;
  } else if (ba.deck !== null && !video) {
    state = `Deck ${ba.deck} is playing it, but no video is imported.`;
  } else if (ba.deck !== null && !cfg.follow_dj_link) {
    state = `Deck ${ba.deck} is playing it, but Follow CDJs is off.`;
  } else {
    state = "";
  }

  return (
    <div className={`games-card games-card-bad-apple ${active ? "active" : ""}`}>
      <div className="games-card-text">
        <strong>Bad Apple!!</strong>
        <p className="hint">
          The shadow-art music video on the array. A CDJ playing a track with
          Bad Apple in its title takes over, and the video follows that deck;
          Start plays it on its own over the show. Stop gives the array back.
        </p>
      </div>
      {active ? (
        <Button className="ghost" onPress={() => client.setGameMode(null)}>
          Stop
        </Button>
      ) : (
        <Button isDisabled={!video || !!progress} onPress={() => client.setGameMode("bad_apple")}>
          Start
        </Button>
      )}

      <div className="bad-apple-body">
        {state && <p className="bad-apple-state" aria-live="polite">{state}</p>}

        <div className="bad-apple-video">
          {video ? (
            <span>
              <strong>{video.title || "Untitled"}</strong> · {clock(video.duration_secs)} ·{" "}
              {video.frames.toLocaleString()} frames at {video.fps.toFixed(video.fps % 1 ? 2 : 0)} fps ·{" "}
              {(video.bytes / 1e6).toFixed(1)}&nbsp;MB
            </span>
          ) : (
            <span className="hint">No video imported. Imported videos stay on this machine and are never shared.</span>
          )}
          {video && !progress && (
            confirmRemove ? (
              <span className="bad-apple-confirm">
                Remove the video?{" "}
                <Button
                  className="danger"
                  onPress={() => {
                    setConfirmRemove(false);
                    removeVideo(client).catch((e) => setError(e instanceof Error ? e.message : String(e)));
                  }}
                >
                  Remove
                </Button>
                <Button className="ghost" onPress={() => setConfirmRemove(false)}>
                  Keep
                </Button>
              </span>
            ) : (
              <Button className="ghost" onPress={() => setConfirmRemove(true)}>
                Remove
              </Button>
            )
          )}
        </div>
        {ba.error && <p className="bad-apple-error">⚠ Couldn't load the imported video: {ba.error}</p>}

        {progress ? (
          <div className="bad-apple-progress">
            <ProgressBar value={progress.fraction} minValue={0} maxValue={1} className="bad-apple-bar">
              {({ percentage }) => (
                <>
                  <Label>
                    {STAGES[progress.stage]}
                    {progress.fraction > 0 && ` · ${Math.round(percentage ?? 0)}%`}
                  </Label>
                  <div className="bad-apple-bar-track">
                    <div className="bad-apple-bar-fill" style={{ width: `${percentage ?? 0}%` }} />
                  </div>
                </>
              )}
            </ProgressBar>
            <Button className="ghost" onPress={() => abort.current?.abort()}>
              Cancel
            </Button>
          </div>
        ) : (
          <div className="bad-apple-import">
            <FileTrigger
              acceptedFileTypes={["video/mp4", ".mp4", ".m4v"]}
              onSelect={(files) => {
                const file = files?.[0];
                if (file) void run({ file });
              }}
            >
              <Button>{video ? "Replace with an MP4…" : "Import an MP4…"}</Button>
            </FileTrigger>
            <form
              className="bad-apple-link"
              onSubmit={(e) => {
                e.preventDefault();
                if (link.trim()) void run({ url: link.trim() });
              }}
            >
              <TextField value={link} onChange={setLink} aria-label="Video link">
                <Input placeholder="or paste a link (YouTube, a direct .mp4)" />
              </TextField>
              <Button type="submit" isDisabled={!link.trim()}>
                {video ? "Replace" : "Import"}
              </Button>
            </form>
          </div>
        )}
        {error && <p className="bad-apple-error">⚠ {error}</p>}

        <div className="bad-apple-settings">
          <SwitchField isSelected={cfg.follow_dj_link} onChange={(on) => set({ follow_dj_link: on })}>
            <SwitchButton className="bad-apple-switch">
              <span className="bad-apple-switch-track" aria-hidden="true" />
              Follow CDJs
            </SwitchButton>
          </SwitchField>
          <NumberField
            className="bad-apple-offset"
            value={cfg.offset_ms}
            onChange={(ms) => Number.isFinite(ms) && set({ offset_ms: Math.round(ms) })}
            step={10}
            minValue={-600_000}
            maxValue={600_000}
          >
            <Label>Deck offset (ms)</Label>
            <Input />
            <Text slot="description" className="hint">
              Positive runs the video ahead of the deck.
            </Text>
          </NumberField>
          <div className="field-row">
            <span>Shape</span>
            <ToggleButtonGroup
              className="segmented"
              aria-label="Shape"
              selectionMode="single"
              disallowEmptySelection
              selectedKeys={[cfg.mapping]}
              onSelectionChange={(keys) => {
                const [mapping] = [...keys];
                if (mapping === "wrap" || mapping === "flat") set({ mapping });
              }}
            >
              <ToggleButton id="wrap">Around the hole</ToggleButton>
              <ToggleButton id="flat">Flat</ToggleButton>
            </ToggleButtonGroup>
          </div>
          <div className="field-row">
            <span>Colour</span>
            <ToggleButtonGroup
              className="segmented bad-apple-tints"
              aria-label="Colour"
              selectionMode="single"
              disallowEmptySelection
              selectedKeys={[tintOf(cfg.hue)]}
              onSelectionChange={(keys) => {
                const tint = TINTS.find((t) => keys.has(t.id));
                if (tint) set({ hue: tint.hue });
              }}
            >
              {TINTS.map((t) => (
                <ToggleButton
                  key={t.id}
                  id={t.id}
                  style={{ ["--tint" as string]: t.hue < 0 ? "#fff" : `hsl(${t.hue * 360} 100% 50%)` }}
                >
                  {t.label}
                </ToggleButton>
              ))}
            </ToggleButtonGroup>
          </div>
          <SwitchField isSelected={cfg.invert} onChange={(invert) => set({ invert })}>
            <SwitchButton className="bad-apple-switch">
              <span className="bad-apple-switch-track" aria-hidden="true" />
              Invert (light the shadows)
            </SwitchButton>
          </SwitchField>
        </div>
      </div>
    </div>
  );
}
