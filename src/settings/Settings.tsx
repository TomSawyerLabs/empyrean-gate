// Settings, split into sections so an operator reads one screen of what they came
// for instead of every panel at once. Each section has its own hash
// (#settings/rig, …) so a bookmark, a pop-out window or a "fix it" link from
// elsewhere lands on it. The live layer stack editor lives on Control and the
// troubleshooting panels on Diagnose.

import { useEffect, useState, type KeyboardEvent } from "react";
import { useGate } from "../state";
import type { AppConfig, RuntimeStatus } from "../types";
import { GeometryPanel, OutputPanel, RedundancyPanel } from "./RigSection";
import { AudioPanel, DjLinkTracksPanel, RhythmPanel } from "./SoundSection";
import { AiPanel, ClientsPanel, PublicFloorPanel, SubmissionsPanel } from "./AccessSection";
import { ThisDevicePanel, UpdatesPanel } from "./SystemSection";

export const SETTINGS_SECTIONS = [
  { id: "rig", label: "Rig", hint: "sACN, geometry, backup" },
  { id: "sound", label: "Sound", hint: "Audio, clock, DJ LINK" },
  { id: "access", label: "Access", hint: "Clients, public floor, submissions, AI" },
  { id: "system", label: "System", hint: "This device, updates" },
] as const;

export type SettingsSection = (typeof SETTINGS_SECTIONS)[number]["id"];

const LAST_SECTION_KEY = "empyrean.settings.section";

function sectionFromHash(): SettingsSection | null {
  const [tab, sub] = location.hash.replace("#", "").split("/");
  if (tab !== "settings") return null;
  return SETTINGS_SECTIONS.find((s) => s.id === sub)?.id ?? null;
}

function initialSection(): SettingsSection {
  const fromHash = sectionFromHash();
  if (fromHash) return fromHash;
  const stored = localStorage.getItem(LAST_SECTION_KEY);
  return SETTINGS_SECTIONS.find((s) => s.id === stored)?.id ?? "rig";
}

/** Something in this section needs a look: shown as a dot on its chip. */
function sectionWarning(id: SettingsSection, config: AppConfig, status: RuntimeStatus | null): string | null {
  if (id === "rig") {
    if (!config.output.enabled) return "sACN output is off";
    if (status?.sacn_error) return "sACN error";
  }
  if (id === "system" && status?.update_available) return "Update available";
  return null;
}

export default function Settings() {
  const { config, status } = useGate();
  const [section, setSection] = useState<SettingsSection>(initialSection);

  useEffect(() => {
    const onHash = () => {
      const fromHash = sectionFromHash();
      if (fromHash) setSection(fromHash);
    };
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  const select = (id: SettingsSection) => {
    setSection(id);
    localStorage.setItem(LAST_SECTION_KEY, id);
    history.replaceState(null, "", `${location.pathname}${location.search}#settings/${id}`);
  };

  // Arrow keys move between chips, as in any tab list.
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const i = SETTINGS_SECTIONS.findIndex((s) => s.id === section);
    const next = SETTINGS_SECTIONS[(i + step + SETTINGS_SECTIONS.length) % SETTINGS_SECTIONS.length];
    select(next.id);
    event.currentTarget.querySelector<HTMLButtonElement>(`[data-section="${next.id}"]`)?.focus();
  };

  if (!config) return <p className="hint">Waiting for backend…</p>;
  return (
    <div className="settings-page">
      <div className="settings-sections" role="tablist" aria-label="Settings sections" onKeyDown={onKeyDown}>
        {SETTINGS_SECTIONS.map((s) => {
          const warning = sectionWarning(s.id, config, status);
          return (
            <button
              key={s.id}
              type="button"
              role="tab"
              id={`settings-tab-${s.id}`}
              data-section={s.id}
              aria-selected={section === s.id}
              aria-controls="settings-section-panel"
              tabIndex={section === s.id ? 0 : -1}
              className={`settings-section-chip ${section === s.id ? "active" : ""}`}
              onClick={() => select(s.id)}
            >
              <span className="settings-section-label">
                {s.label}
                {warning && <span className="settings-section-dot" aria-label={warning} />}
              </span>
              <span className="settings-section-hint">{s.hint}</span>
            </button>
          );
        })}
      </div>
      <div
        className="settings-section-body"
        id="settings-section-panel"
        role="tabpanel"
        aria-labelledby={`settings-tab-${section}`}
      >
        {section === "rig" && (
          <>
            <OutputPanel config={config} />
            <GeometryPanel config={config} />
            <RedundancyPanel config={config} />
          </>
        )}
        {section === "sound" && (
          <>
            <AudioPanel config={config} />
            <RhythmPanel config={config} />
            {config.rhythm.source === "pro_dj_link" && <DjLinkTracksPanel />}
          </>
        )}
        {section === "access" && (
          <>
            <ClientsPanel />
            <PublicFloorPanel config={config} />
            <SubmissionsPanel config={config} />
            <AiPanel config={config} />
          </>
        )}
        {section === "system" && (
          <>
            <ThisDevicePanel />
            <UpdatesPanel config={config} />
          </>
        )}
      </div>
    </div>
  );
}
