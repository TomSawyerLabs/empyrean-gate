// The "Why dark?" reasoning against the backend's own default status and config
// (tests/fixtures, regenerated from Rust), adjusted per case.

import { describe, expect, test } from "bun:test";
import defaultConfig from "../tests/fixtures/default-config.json";
import defaultStatus from "../tests/fixtures/default-status.json";
import { describeEntry, diagnose, lastDarkening, verdict } from "./lightDiagnosis";
import type { AppConfig, LightReport, RuntimeStatus } from "./types";

/** A rig that is lit: output on, sending, a layer playing, wire bright. */
function lit(): { status: RuntimeStatus; config: AppConfig } {
  const config = structuredClone(defaultConfig) as unknown as AppConfig;
  config.output.enabled = true;
  config.render.master_brightness = 1;
  const status = structuredClone(defaultStatus) as unknown as RuntimeStatus;
  status.engine_fps = 60;
  status.sacn_enabled = true;
  status.sacn_pps = 11520;
  status.sacn_universes = 192;
  status.light_path = {
    ...status.light_path,
    sending: true,
    effective_master: 1,
    audio_follow: 1,
    output_fade: 1,
    layers_live: 3,
    level: { max: 0.9, mean: 0.2 },
  };
  return { status, config };
}

const judge = ({ status, config }: { status: RuntimeStatus; config: AppConfig }) =>
  verdict(status, config, diagnose(status, config));

describe("verdict", () => {
  test("a lit rig says so, with the measured level", () => {
    const v = judge(lit());
    expect(v.state).toBe("lit");
    expect(v.headline).toContain("90%");
  });

  test("output off is the cause, with the fix", () => {
    const rig = lit();
    rig.status.sacn_enabled = false;
    rig.status.light_path.sending = false;
    rig.status.light_path.level = { max: 0, mean: 0 };
    const v = judge(rig);
    expect(v.state).toBe("dark");
    expect(v.headline).toContain("sACN output is off");
    expect(v.fix).toEqual({ kind: "output_on" });
  });

  test("a GPU failure outranks everything after it", () => {
    const rig = lit();
    rig.status.gpu_error = "device lost";
    rig.status.sacn_enabled = false;
    expect(judge(rig).headline).toContain("GPU unavailable");
  });

  test("following a leader is not a fault", () => {
    const rig = lit();
    rig.status.light_path.sending = false;
    rig.status.light_path.holds.follower = true;
    const v = judge(rig);
    expect(v.state).toBe("standby");
    expect(v.headline).toContain("this machine is the backup");
  });

  test("test mode, the DJ LINK drop, and a zero master each name themselves", () => {
    const test1 = lit();
    test1.status.test.active = true;
    test1.status.test.summary = "Blackout";
    expect(judge(test1).fix).toEqual({ kind: "disarm_test" });
    expect(judge(test1).state).toBe("dim");
    test1.status.light_path.level = { max: 0, mean: 0 };
    expect(judge(test1).headline).toBe("Test mode: overriding the show with Blackout.");

    const drop = lit();
    drop.status.light_path.master_drop_latched = true;
    expect(judge(drop).headline).toContain("master audio dropped");

    const master = lit();
    master.config.render.master_brightness = 0;
    master.status.light_path.effective_master = 0;
    expect(judge(master).fix).toEqual({ kind: "master_full" });
  });

  test("black frames with nothing upstream blame the show itself", () => {
    const rig = lit();
    rig.status.light_path.level = { max: 0, mean: 0 };
    expect(judge(rig).headline).toContain("rendering black");
  });
});

describe("lastDarkening", () => {
  const report = (journal: LightReport["journal"]): LightReport => ({
    now: lit().status.light_path,
    history: [
      { ago_ms: 6000, max: 0.9, mean: 0.2, sending: true },
      { ago_ms: 5900, max: 0.9, mean: 0.2, sending: true },
      { ago_ms: 4200, max: 0.8, mean: 0.2, sending: true },
      { ago_ms: 4100, max: 0, mean: 0, sending: false },
      { ago_ms: 100, max: 0, mean: 0, sending: false },
    ],
    journal,
  });

  test("finds the drop and the action just before it", () => {
    const off = { ago_ms: 4150, kind: "gate", detail: { gate: "output_enabled", on: false }, client: "Layout test" };
    const derived = { ago_ms: 4140, kind: "gate", detail: { gate: "sending", on: false }, client: "Layout test" };
    const unrelated = { ago_ms: 20000, kind: "master", detail: { brightness: 0.1 }, client: "Phone" };
    const moment = lastDarkening(report([unrelated, off, derived]));
    expect(moment?.agoMs).toBe(4100);
    expect(moment?.cause).toBe(off);
    expect(describeEntry(off)).toBe("“Layout test” turned sACN output off");
  });

  test("a drop with no explaining event says so", () => {
    expect(lastDarkening(report([]))?.cause).toBeNull();
  });

  test("no drop in the window", () => {
    const r = report([]);
    r.history = r.history.map((s) => ({ ...s, max: 0.9, sending: true }));
    expect(lastDarkening(r)).toBeNull();
  });
});
