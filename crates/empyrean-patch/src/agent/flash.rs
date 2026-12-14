//! The flash guard: does a stretch of frames flash fast enough, over enough
//! of the ring, to risk a photosensitive seizure? Agents' patches are checked
//! with it before they reach the gate.
//!
//! The test is WCAG 2's general flash threshold, read for a ring of LEDs
//! that fills a dancer's view: a *flash* is a pair of opposing changes in
//! relative luminance of at least 0.1 where the darker side is below 0.8,
//! and more than three flashes in any one second is too many. One LED
//! flashing is nothing; the patch fails when over a quarter of the LEDs do
//! (the threshold's "area" condition, for a light that is the whole view).
//! WCAG's separate red-flash rule is not checked.

use serde::Serialize;

/// Luminance change that counts (0..1 relative luminance).
const STEP: f32 = 0.1;
/// A change counts only while the darker side is below this.
const DARK: f32 = 0.8;
/// Opposing changes allowed in any one second: three flashes.
const CHANGES_PER_SECOND: usize = 6;
/// Share of LEDs that may flash too fast.
const AREA: f64 = 0.25;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlashReport {
    /// Passed.
    pub ok: bool,
    /// Share of LEDs flashing more than three times in some second.
    pub share: f64,
    /// The fastest any LED flashed, in flashes per second.
    pub fastest: f64,
}

impl FlashReport {
    /// Why it failed, for the agent and the operator.
    pub fn reason(&self) -> String {
        format!(
            "it flashes too fast for a dance floor: {:.0}% of the ring flashes more than 3 times a second \
             (up to {:.1}); keep changes of brightness across the ring under 3 a second",
            self.share * 100.0,
            self.fastest
        )
    }
}

fn linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn luminance(px: &[u8]) -> f32 {
    0.2126 * linear(px[0]) + 0.7152 * linear(px[1]) + 0.0722 * linear(px[2])
}

/// One LED's luminance over time, reduced to the times it changed
/// direction by a step that counts.
#[derive(Default, Clone)]
struct Track {
    /// The extreme since the last counted change (or the first sample).
    extreme: f32,
    /// +1 rising, -1 falling, 0 not yet moved.
    dir: i8,
    started: bool,
    changes: Vec<f32>,
}

impl Track {
    fn feed(&mut self, t: f32, l: f32) {
        if !self.started {
            self.started = true;
            self.extreme = l;
            return;
        }
        let rising = l > self.extreme;
        let moved = (l - self.extreme).abs() >= STEP && l.min(self.extreme) < DARK;
        match self.dir {
            0 if moved => {
                self.dir = if rising { 1 } else { -1 };
                self.changes.push(t);
                self.extreme = l;
            }
            0 => {}
            1 if rising => self.extreme = l,
            -1 if !rising => self.extreme = l,
            _ if moved => {
                self.dir = -self.dir;
                self.changes.push(t);
                self.extreme = l;
            }
            _ => {}
        }
    }

    /// Most counted changes inside any one-second window.
    fn worst_second(&self) -> usize {
        let mut worst = 0;
        let mut start = 0;
        for (end, &t) in self.changes.iter().enumerate() {
            while t - self.changes[start] > 1.0 {
                start += 1;
            }
            worst = worst.max(end - start + 1);
        }
        worst
    }
}

/// Check `frames` (time in seconds, RGB bytes for every LED, all the same
/// length), in order. Use the whole frame rate: dropped frames hide flashes.
pub fn check(frames: &[(f32, &[u8])]) -> FlashReport {
    let leds = frames.first().map_or(0, |(_, rgb)| rgb.len() / 3);
    if leds == 0 {
        return FlashReport { ok: true, share: 0.0, fastest: 0.0 };
    }
    let mut tracks = vec![Track::default(); leds];
    for (t, rgb) in frames {
        for (track, px) in tracks.iter_mut().zip(rgb.chunks_exact(3)) {
            track.feed(*t, luminance(px));
        }
    }
    let worst: Vec<usize> = tracks.iter().map(Track::worst_second).collect();
    let over = worst.iter().filter(|w| **w > CHANGES_PER_SECOND).count();
    let share = over as f64 / leds as f64;
    let fastest = worst.iter().copied().max().unwrap_or(0) as f64 / 2.0;
    FlashReport { ok: share <= AREA, share: (share * 1000.0).round() / 1000.0, fastest }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEDS: usize = 100;
    const FPS: f32 = 60.0;

    /// 1.5 s at 60 fps; `lit(t, led)` gives each LED's gray level.
    fn clip(lit: impl Fn(f32, usize) -> u8) -> Vec<(f32, Vec<u8>)> {
        (0..90)
            .map(|f| {
                let t = f as f32 / FPS;
                let rgb = (0..LEDS).flat_map(|i| [lit(t, i); 3]).collect();
                (t, rgb)
            })
            .collect()
    }

    fn run(frames: &[(f32, Vec<u8>)]) -> FlashReport {
        let refs: Vec<(f32, &[u8])> = frames.iter().map(|(t, rgb)| (*t, rgb.as_slice())).collect();
        check(&refs)
    }

    fn strobe(hz: f32) -> impl Fn(f32, usize) -> u8 {
        move |t, _| if (t * hz).fract() < 0.5 { 255 } else { 0 }
    }

    #[test]
    fn a_ten_hertz_strobe_fails() {
        let r = run(&clip(strobe(10.0)));
        assert!(!r.ok);
        assert_eq!(r.share, 1.0);
        assert!(r.fastest >= 9.0, "{r:?}");
        assert!(r.reason().contains("100%"));
    }

    #[test]
    fn a_beat_pulse_passes() {
        // 128 BPM is about 2.1 flashes a second.
        assert!(run(&clip(strobe(128.0 / 60.0))).ok);
        // A smooth sine at 2 Hz: two flashes a second.
        let sine = |t: f32, _| (127.5 + 127.5 * (t * 2.0 * std::f32::consts::TAU).sin()) as u8;
        assert!(run(&clip(sine)).ok);
    }

    #[test]
    fn a_small_strobing_area_passes_a_large_one_fails() {
        let tenth = strobe(10.0);
        assert!(run(&clip(|t, i| if i < LEDS / 10 { tenth(t, i) } else { 40 })).ok);
        assert!(!run(&clip(|t, i| if i < LEDS / 2 { tenth(t, i) } else { 40 })).ok);
    }

    #[test]
    fn small_or_bright_flicker_does_not_count() {
        // Between two dim levels, under the 0.1 step.
        assert!(run(&clip(|t, _| if (t * 10.0).fract() < 0.5 { 60 } else { 40 })).ok);
        // Between two bright levels: the darker side is over 0.8.
        assert!(run(&clip(|t, _| if (t * 10.0).fract() < 0.5 { 255 } else { 240 })).ok);
    }

    #[test]
    fn luminance_not_rgb_decides() {
        // Full blue on and off at 10 Hz: every channel jumps, but blue
        // carries little luminance.
        let frames: Vec<(f32, Vec<u8>)> = (0..90)
            .map(|f| {
                let t = f as f32 / FPS;
                let px = if (t * 10.0).fract() < 0.5 { [0, 0, 255] } else { [0, 0, 0] };
                (t, px.repeat(LEDS))
            })
            .collect();
        // Pure blue is 0.0722 relative luminance: under the 0.1 step.
        assert!(run(&frames).ok);
    }
}
