//! What a frame looks like, in numbers: enough for an agent that cannot see
//! the picture to tell black from lit, one color from many, still from
//! moving (compare two frames). The `snapshot` tool reports these for every
//! frame, on the gate (from the engine's frames) and in the browser (from
//! the playground's, through the wasm build).

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameStats {
    /// Share of LEDs visibly lit (brightest channel over 4%).
    pub lit: f64,
    /// Mean brightness over all LEDs, 0..1 (brightest channel).
    pub mean: f64,
    /// Brightest LED, 0..1.
    pub peak: f64,
    /// Hues of the lit LEDs, biggest share first (at most four), from a
    /// twelve-bin histogram. Unsaturated light counts as `white`.
    pub colors: Vec<ColorShare>,
    /// Mean brightness per ring band, outer edge first (eight bands).
    pub radial: Vec<f64>,
    /// Mean brightness per eighth of the circle, from spoke 0 (bottom)
    /// counter-clockwise.
    pub angular: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ColorShare {
    pub name: &'static str,
    /// 0..1 (0 red, 1/3 green, 2/3 blue); none for white.
    pub hue: Option<f64>,
    pub share: f64,
}

const HUE_NAMES: [&str; 12] = [
    "red",
    "orange",
    "yellow",
    "chartreuse",
    "green",
    "spring green",
    "cyan",
    "azure",
    "blue",
    "violet",
    "magenta",
    "rose",
];

/// The numbers for one frame of `spokes` × `pixels` RGB bytes, spoke-major,
/// pixel 0 at the outer end.
pub fn frame_stats(rgb: &[u8], spokes: usize, pixels: usize) -> FrameStats {
    let total = (spokes * pixels).max(1) as f64;
    let mut bins = [0f64; 13]; // 12 hues + white
    let mut radial = [0f64; 8];
    let mut angular = [0f64; 8];
    let (mut lit, mut sum, mut peak) = (0usize, 0f64, 0f64);
    for s in 0..spokes {
        let sector = ((s as f64 / spokes as f64) * 8.0).floor().min(7.0) as usize;
        for i in 0..pixels {
            let o = (s * pixels + i) * 3;
            let Some(px) = rgb.get(o..o + 3) else { continue };
            let (r, g, b) = (px[0] as f64 / 255.0, px[1] as f64 / 255.0, px[2] as f64 / 255.0);
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            sum += max;
            peak = peak.max(max);
            radial[((i as f64 / pixels as f64) * 8.0).floor().min(7.0) as usize] += max;
            angular[sector] += max;
            if max <= 0.04 {
                continue;
            }
            lit += 1;
            if (max - min) / max < 0.2 {
                bins[12] += max;
                continue;
            }
            bins[(hue_of(r, g, b, max, min) * 12.0).round() as usize % 12] += max;
        }
    }
    let weight: f64 = bins.iter().sum();
    let mut colors: Vec<ColorShare> = bins
        .iter()
        .enumerate()
        .map(|(n, w)| ColorShare {
            name: if n == 12 { "white" } else { HUE_NAMES[n] },
            hue: (n < 12).then(|| n as f64 / 12.0),
            share: if weight > 0.0 { w / weight } else { 0.0 },
        })
        .filter(|c| c.share >= 0.05)
        .collect();
    // Stable, as the TypeScript sort was: equal shares keep hue order.
    colors.sort_by(|a, b| b.share.total_cmp(&a.share));
    colors.truncate(4);
    for c in &mut colors {
        c.share = round(c.share);
    }
    let band = (spokes as f64 * (pixels as f64 / 8.0)).max(f64::MIN_POSITIVE);
    let eighth = ((spokes as f64 / 8.0) * pixels as f64).max(f64::MIN_POSITIVE);
    FrameStats {
        lit: round(lit as f64 / total),
        mean: round(sum / total),
        peak: round(peak),
        colors,
        radial: radial.iter().map(|v| round(v / band)).collect(),
        angular: angular.iter().map(|v| round(v / eighth)).collect(),
    }
}

fn hue_of(r: f64, g: f64, b: f64, max: f64, min: f64) -> f64 {
    let d = max - min;
    let h = if max == r {
        ((g - b) / d + 6.0) % 6.0
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h / 6.0
}

fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPOKES: usize = 8;
    const PIXELS: usize = 16;

    fn frame(f: impl Fn(usize, usize) -> [u8; 3]) -> Vec<u8> {
        let mut out = Vec::with_capacity(SPOKES * PIXELS * 3);
        for s in 0..SPOKES {
            for i in 0..PIXELS {
                out.extend_from_slice(&f(s, i));
            }
        }
        out
    }

    #[test]
    fn black_is_unlit_with_no_colors() {
        let s = frame_stats(&frame(|_, _| [0, 0, 0]), SPOKES, PIXELS);
        assert_eq!((s.lit, s.mean), (0.0, 0.0));
        assert!(s.colors.is_empty());
    }

    #[test]
    fn names_the_hues_and_where_the_light_is() {
        // Outer half red, inner half blue, only on the first half of the spokes.
        let s = frame_stats(
            &frame(|sp, i| {
                if sp >= SPOKES / 2 {
                    [0, 0, 0]
                } else if i < PIXELS / 2 {
                    [255, 0, 0]
                } else {
                    [0, 0, 255]
                }
            }),
            SPOKES,
            PIXELS,
        );
        assert_eq!(s.lit, 0.5);
        assert_eq!(s.peak, 1.0);
        let mut names: Vec<&str> = s.colors.iter().map(|c| c.name).collect();
        names.sort();
        assert_eq!(names, ["blue", "red"]);
        assert!(s.angular[..4].iter().all(|v| *v == 1.0));
        assert!(s.angular[4..].iter().all(|v| *v == 0.0));
        assert!(s.radial.iter().all(|v| *v == 0.5));
    }

    #[test]
    fn unsaturated_light_is_white() {
        let s = frame_stats(&frame(|_, _| [200, 200, 210]), SPOKES, PIXELS);
        assert_eq!(s.colors[0].name, "white");
        assert_eq!(serde_json::to_value(&s.colors[0]).unwrap()["hue"], serde_json::Value::Null);
    }
}
