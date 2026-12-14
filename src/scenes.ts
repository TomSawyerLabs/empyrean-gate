import type { LayerCfg } from "./types";
// The attribute is for Node, which loads this file in the Playwright tests.
import scenes from "../crates/empyrean-patch/src/scenes.json" with { type: "json" };

export interface ScenePreset {
  id: string;
  name: string;
  source: string;
  description: string;
  palette: string[];
  masterSpeed: number;
  walkSpeed: number;
  walkDepth: number;
  layers: LayerCfg[];
}

/**
 * Procedural scene studies translated from the authored Uprising-Data library.
 * They borrow the saved pieces' palette, motion, and compositing ideas without
 * requiring their source videos. The slow walk only varies parameters within
 * each composition; it never changes which layers are playing.
 *
 * One source for the UI and the patch core: `scenes.json` in the patch crate,
 * which also converts each study into a built-in patch preset
 * (`crates/empyrean-patch/src/presets.rs`).
 */
export const SCENE_PRESETS: ScenePreset[] = scenes as ScenePreset[];
