// Bad Apple!! on the Games tab (plans/bad-apple.md): where the video comes
// from (the Gate fetches it itself, or takes an MP4 from here, and converts
// it), start or stop the takeover, and set how it follows the decks and looks
// on the ring. Gate machine only, like starting a game: the backend refuses
// the rest. Guests have the secret page (/#badapple) instead.

import { useEffect, useState } from "react";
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
import { cancelJob, downloadVideo, removeVideo, uploadVideo } from "./badAppleSource";
import type { BadAppleConfig, BadAppleStatus } from "./types";

const TINTS: { id: string; label: string; hue: number }[] = [
  { id: "white", label: "White", hue: -1 },
  { id: "red", label: "Red", hue: 0 },
  { id: "amber", label: "Amber", hue: 0.08 },
  { id: "green", label: "Green", hue: 0.33 },
  { id: "cyan", label: "Cyan", hue: 0.5 },
  { id: "blue", label: "Blue", hue: 0.64 },
  { id: "violet", label: "Violet", hue: 0.78 },
];

const STAGES: Record<NonNullable<BadAppleStatus["job"]>["stage"], string> = {
  downloading: "Downloading",
  receiving: "Uploading",
  converting: "Converting",
};

export function clock(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

function tintOf(hue: number): string {
  if (hue < 0) return "white";
  return TINTS.reduce((best, t) => (t.hue >= 0 && Math.abs(t.hue - hue) < Math.abs(best.hue - hue) ? t : best), TINTS[1]!).id;
}

/** One line for what the array is doing with Bad Apple!!, or "". */
function stateLine(ba: BadAppleStatus, cfg: BadAppleConfig): string {
  const { playing, video } = ba;
  if (playing) {
    const at = `${clock(playing.position_secs)} of ${clock(video?.duration_secs ?? 0)}`;
    if (playing.deck !== null) {
      const look = cfg.deck_look === "mask" ? " · masking the show" : "";
      if (playing.paused) return `Deck ${playing.deck} paused · holding the frame for 8 s${look} · ${at}`;
      const version = playing.other_version ? " (another version, beat-matched)" : "";
      return `Following deck ${playing.deck}${version}${look} · ${at}`;
    }
    if (playing.listener) {
      return playing.paused
        ? `Paused on the phone that started it · ${at}`
        : `Following the phone that started it · ${at}`;
    }
    return `Playing without a deck or phone · ${at}`;
  }
  if (ba.deck !== null && ba.dismissed) {
    return `Stopped while deck ${ba.deck} plays it · it follows decks again once no deck is on the track`;
  }
  if (ba.deck !== null && !video) return `Deck ${ba.deck} is playing it, but the Gate has no video yet.`;
  if (ba.deck !== null && !cfg.follow_dj_link) return `Deck ${ba.deck} is playing it, but Follow CDJs is off.`;
  return "";
}

export default function BadAppleCard() {
  const { client, config, status } = useGate();
  const ba = status?.bad_apple;
  const active = status?.game.active === "bad_apple";
  const [error, setError] = useState<string | null>(null);
  const [link, setLink] = useState(config?.bad_apple.source_url ?? "");
  const [confirmRemove, setConfirmRemove] = useState(false);
  const savedLink = config?.bad_apple.source_url;
  useEffect(() => {
    if (savedLink !== undefined) setLink(savedLink);
  }, [savedLink]);

  if (!config || !ba) return null;
  const cfg = config.bad_apple;
  const set = (patch: Partial<BadAppleConfig>) => client.setConfig({ ...config, bad_apple: { ...cfg, ...patch } });
  const attempt = (call: Promise<void>) => {
    setError(null);
    call.catch((e) => setError(e instanceof Error ? e.message : String(e)));
  };

  const video = ba.video;
  const job = ba.job;
  const state = stateLine(ba, cfg);

  return (
    <div className={`games-card games-card-bad-apple ${active ? "active" : ""}`}>
      <div className="games-card-text">
        <strong>Bad Apple!!</strong>
        <p className="hint">
          The shadow-art music video on the array. A CDJ playing a track with
          Bad Apple in its title makes it part of the show; Start plays it on
          its own. Guests start it at <code>/#badapple</code> (or by typing
          “badapple”) and hear it on their phone.
        </p>
      </div>
      {active ? (
        <Button className="ghost" onPress={() => client.setGameMode(null)}>
          Stop
        </Button>
      ) : (
        <Button isDisabled={!video} onPress={() => client.setGameMode("bad_apple")}>
          Start
        </Button>
      )}

      <div className="bad-apple-body">
        {state && <p className="bad-apple-state" aria-live="polite">{state}</p>}

        <div className="bad-apple-video">
          {video ? (
            <span>
              <strong>{video.title || "Untitled"}</strong> · {clock(video.duration_secs)} ·{" "}
              {video.frames.toLocaleString()} frames at {video.fps.toFixed(video.fps % 1 ? 2 : 0)} fps
              {ba.audio ? " · with audio" : ""}
            </span>
          ) : (
            <span className="hint">
              No video yet. Download it or upload an MP4 below; the Gate keeps it on this machine.
            </span>
          )}
          {video && !job && (
            confirmRemove ? (
              <span className="bad-apple-confirm">
                Remove the video? This also stops the automatic download.{" "}
                <Button
                  className="danger"
                  onPress={() => {
                    setConfirmRemove(false);
                    attempt(removeVideo(client));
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
        {ba.error && <p className="bad-apple-error">⚠ Couldn't load the stored video: {ba.error}</p>}

        {job ? (
          <div className="bad-apple-progress">
            <ProgressBar
              value={job.fraction}
              minValue={0}
              maxValue={1}
              isIndeterminate={job.fraction <= 0}
              className="bad-apple-bar"
            >
              {({ percentage }) => (
                <>
                  <Label>
                    {STAGES[job.stage]}
                    {job.fraction > 0 && ` · ${Math.round(percentage ?? 0)}%`}
                  </Label>
                  <div className="bad-apple-bar-track">
                    <div className="bad-apple-bar-fill" style={{ width: `${percentage ?? 0}%` }} />
                  </div>
                </>
              )}
            </ProgressBar>
            <Button className="ghost" onPress={() => attempt(cancelJob(client))}>
              Cancel
            </Button>
          </div>
        ) : (
          <div className="bad-apple-import">
            <form
              className="bad-apple-link"
              onSubmit={(e) => {
                e.preventDefault();
                const url = link.trim();
                if (!url) return;
                if (url !== cfg.source_url) set({ source_url: url });
                attempt(downloadVideo(client));
              }}
            >
              <TextField value={link} onChange={setLink} aria-label="Source link">
                <Input placeholder="A YouTube link or a direct .mp4" />
              </TextField>
              <Button type="submit" isDisabled={!link.trim()}>
                {video && link.trim() === cfg.source_url ? "Download again" : "Download"}
              </Button>
            </form>
            <FileTrigger
              acceptedFileTypes={["video/mp4", ".mp4", ".m4v"]}
              onSelect={(files) => {
                const file = files?.[0];
                if (file) attempt(uploadVideo(client, file));
              }}
            >
              <Button className="ghost">Upload an MP4…</Button>
            </FileTrigger>
          </div>
        )}
        {ba.job_error && <p className="bad-apple-error">⚠ {ba.job_error}</p>}
        {error && <p className="bad-apple-error">⚠ {error}</p>}

        <div className="bad-apple-settings">
          <SwitchField isSelected={cfg.auto_download} onChange={(on) => set({ auto_download: on })}>
            <SwitchButton className="bad-apple-switch">
              <span className="bad-apple-switch-track" aria-hidden="true" />
              Download it automatically when it's missing
            </SwitchButton>
          </SwitchField>
          <SwitchField isSelected={cfg.follow_dj_link} onChange={(on) => set({ follow_dj_link: on })}>
            <SwitchButton className="bad-apple-switch">
              <span className="bad-apple-switch-track" aria-hidden="true" />
              Follow CDJs
            </SwitchButton>
          </SwitchField>
          <div className="field-row">
            <span>When a deck plays it</span>
            <ToggleButtonGroup
              className="segmented"
              aria-label="When a deck plays it"
              selectionMode="single"
              disallowEmptySelection
              selectedKeys={[cfg.deck_look]}
              onSelectionChange={(keys) => {
                const [look] = [...keys];
                if (look === "mask" || look === "video") set({ deck_look: look });
              }}
            >
              <ToggleButton id="mask">Mask the show</ToggleButton>
              <ToggleButton id="video">Replace the show</ToggleButton>
            </ToggleButtonGroup>
          </div>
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
              Positive runs the video ahead of the deck: raise it if the picture
              lags the music. A version of the song with a different length
              loops the video on the track's beats instead.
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
