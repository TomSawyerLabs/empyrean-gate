//! Bad Apple!!: a video file into the frame pack (plans/bad-apple.md, phase 2).
//!
//! The Gate converts on its own, whether the file was downloaded at runtime or
//! uploaded from the card, through one seam: `VideoSource` hands over each
//! decoded picture's luma plane. Windows Media Foundation is the backend
//! (Source Reader, hardware transforms allowed, NV12 out, so the Y plane is
//! the luma and nothing converts colour). Other systems have no backend yet
//! and say so; ffmpeg would be the natural second one.

use crate::badapple::{HEIGHT, MAX_FRAMES, PIXELS, PackBuilder, WIDTH};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Grey levels in a pack (the shader's tint ramp is built for these).
const LEVELS: u32 = 16;

/// One decoded picture's luma, already cropped to what the video shows.
pub struct LumaFrame<'a> {
    pub width: usize,
    pub height: usize,
    /// Bytes from one row to the next in `data`.
    pub stride: usize,
    pub data: &'a [u8],
    /// Video ("studio") range, 16..=235, rather than 0..=255.
    pub limited_range: bool,
    pub time_secs: f64,
}

/// A decoder: frames in presentation order, each lent to `f` while it is
/// locked.
pub trait VideoSource {
    fn fps(&self) -> f64;
    fn duration_secs(&self) -> Option<f64>;
    /// Decode the next frame into `f`; `false` at the end of the video.
    fn next_frame(&mut self, f: &mut dyn FnMut(LumaFrame<'_>)) -> Result<bool, String>;
}

/// The video decoder for this system.
pub fn open(path: &Path) -> Result<Box<dyn VideoSource>, String> {
    #[cfg(windows)]
    {
        mf::MfSource::open(path).map(|s| Box::new(s) as Box<dyn VideoSource>)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Converting video needs the Gate machine to run Windows (Media Foundation); \
             no other video decoder is built in yet."
            .into())
    }
}

/// Decode every frame of `path` into a pack titled `title`. `progress` gets
/// 0..1 when the video's length is known; `cancel` stops it between frames.
pub fn convert(
    path: &Path,
    title: &str,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let mut source = open(path)?;
    let fps = source.fps();
    if !(1.0..=120.0).contains(&fps) {
        return Err(format!("The video's frame rate ({fps:.2} fps) is not one the Gate can play."));
    }
    let duration = source.duration_secs().filter(|d| *d > 0.0);
    let mut pack = PackBuilder::new();
    let mut grey = vec![0u8; PIXELS];
    let mut reported = -1.0f32;
    let mut first = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled.".into());
        }
        let mut time = None;
        let more = source.next_frame(&mut |frame| {
            to_pack_frame(&frame, &mut grey);
            time = Some(frame.time_secs);
        })?;
        if !more {
            break;
        }
        let Some(time) = time else { continue };
        // Place each picture by its timestamp, counted from the first one (an
        // encoder's reordering delay can start the video a frame late): a
        // frame the encoder dropped is the one before it held, and a late
        // duplicate is skipped.
        let start = *first.get_or_insert(time);
        let index = ((time - start) * fps).round().max(0.0) as usize;
        if index < pack.len() {
            continue;
        }
        while pack.len() < index {
            pack.repeat_last();
        }
        pack.push(&grey);
        if pack.len() > MAX_FRAMES as usize {
            return Err(format!(
                "The video is longer than {} frames; at most ten minutes at 30 fps can be converted.",
                MAX_FRAMES
            ));
        }
        if let Some(duration) = duration {
            let done = (time / duration).clamp(0.0, 1.0) as f32;
            if done - reported >= 0.01 {
                reported = done;
                progress(done);
            }
        }
    }
    if pack.len() == 0 {
        return Err("The video has no frames the Gate could decode.".into());
    }
    progress(1.0);
    Ok(pack.finish(title, (fps * 1000.0).round() as u32))
}

/// Cover-crop to 4:3, box-filter down to the pack size, and quantize to
/// LEVELS greys (stored as 0, 17, 34 … 255).
fn to_pack_frame(frame: &LumaFrame<'_>, out: &mut [u8]) {
    let aspect = WIDTH as f64 / HEIGHT as f64;
    let (w, h) = (frame.width as f64, frame.height as f64);
    let cw = w.min(h * aspect);
    let ch = cw / aspect;
    let (cx, cy) = ((w - cw) / 2.0, (h - ch) / 2.0);
    let span = |origin: f64, size: f64, n: usize, i: usize, limit: usize| {
        let a = (origin + size * i as f64 / n as f64).floor() as usize;
        let b = (origin + size * (i + 1) as f64 / n as f64).floor() as usize;
        let a = a.min(limit - 1);
        (a, b.clamp(a + 1, limit))
    };
    let cols: Vec<(usize, usize)> = (0..WIDTH).map(|x| span(cx, cw, WIDTH, x, frame.width)).collect();
    let step = 255.0 / (LEVELS - 1) as f32;
    for y in 0..HEIGHT {
        let (r0, r1) = span(cy, ch, HEIGHT, y, frame.height);
        for (x, &(c0, c1)) in cols.iter().enumerate() {
            let mut sum = 0u32;
            for r in r0..r1 {
                let row = &frame.data[r * frame.stride..];
                sum += row[c0..c1].iter().map(|&v| u32::from(v)).sum::<u32>();
            }
            let mean = sum as f32 / ((r1 - r0) * (c1 - c0)) as f32;
            let v = if frame.limited_range { (mean - 16.0) * 255.0 / 219.0 } else { mean };
            out[y * WIDTH + x] = ((v.clamp(0.0, 255.0) / step).round() * step).round() as u8;
        }
    }
}

#[cfg(windows)]
mod mf {
    use super::{LumaFrame, VideoSource};
    use std::path::Path;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Variant::VT_UI8;
    use windows::core::{HSTRING, Interface};

    /// COM and Media Foundation, started and stopped on this thread.
    struct Runtime;

    impl Runtime {
        fn start() -> Result<Self, String> {
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED)
                    .ok()
                    .map_err(|e| format!("COM would not start: {e}"))?;
                if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                    CoUninitialize();
                    return Err(format!("Media Foundation would not start: {e}"));
                }
            }
            Ok(Runtime)
        }
    }

    impl Drop for Runtime {
        fn drop(&mut self) {
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
        }
    }

    struct Format {
        /// The visible picture inside the decoded surface.
        crop: (usize, usize, usize, usize),
        surface_height: usize,
        stride: usize,
        limited_range: bool,
    }

    pub struct MfSource {
        // Declared before `_runtime` so it is released before MF shuts down.
        reader: IMFSourceReader,
        format: Format,
        fps: f64,
        duration: Option<f64>,
        _runtime: Runtime,
    }

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    impl MfSource {
        pub fn open(path: &Path) -> Result<Self, String> {
            let runtime = Runtime::start()?;
            let fail = |what: &str, e: windows::core::Error| format!("{what}: {}", e.message());
            unsafe {
                let mut attributes = None;
                MFCreateAttributes(&mut attributes, 2).map_err(|e| fail("Media Foundation", e))?;
                let attributes = attributes.ok_or("Media Foundation returned no attribute store")?;
                attributes
                    .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                    .map_err(|e| fail("Media Foundation", e))?;
                attributes
                    .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
                    .map_err(|e| fail("Media Foundation", e))?;
                let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &attributes)
                    .map_err(|e| fail("The video would not open", e))?;
                reader
                    .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                    .map_err(|e| fail("Media Foundation", e))?;
                reader
                    .SetStreamSelection(VIDEO, true)
                    .map_err(|e| fail("The file has no video stream", e))?;
                let wanted = MFCreateMediaType().map_err(|e| fail("Media Foundation", e))?;
                wanted
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .map_err(|e| fail("Media Foundation", e))?;
                wanted
                    .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                    .map_err(|e| fail("Media Foundation", e))?;
                reader
                    .SetCurrentMediaType(VIDEO, None, &wanted)
                    .map_err(|e| fail("This system cannot decode the video's format", e))?;
                let current = reader.GetCurrentMediaType(VIDEO).map_err(|e| fail("Media Foundation", e))?;
                let fps = current
                    .GetUINT64(&MF_MT_FRAME_RATE)
                    .ok()
                    .map(|r| (r >> 32) as f64 / (r as u32).max(1) as f64)
                    .ok_or("The video does not say its frame rate")?;
                let format = read_format(&current)?;
                let duration = reader
                    .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                    .ok()
                    .and_then(|v| {
                        let inner = &v.Anonymous.Anonymous;
                        (inner.vt == VT_UI8).then(|| inner.Anonymous.uhVal as f64 / 1e7)
                    });
                log::info!(
                    "bad apple: decoding {} with Media Foundation (hardware transforms allowed): \
                     {}x{} visible, {fps:.3} fps, {}",
                    path.display(),
                    format.crop.2,
                    format.crop.3,
                    duration.map(|d| format!("{d:.1} s")).unwrap_or_else(|| "length unknown".into()),
                );
                Ok(MfSource { reader, format, fps, duration, _runtime: runtime })
            }
        }
    }

    fn read_format(ty: &IMFMediaType) -> Result<Format, String> {
        unsafe {
            let size = ty
                .GetUINT64(&MF_MT_FRAME_SIZE)
                .map_err(|e| format!("The video does not say its size: {}", e.message()))?;
            let (width, height) = ((size >> 32) as usize, (size as u32) as usize);
            if width == 0 || height == 0 {
                return Err("The video's frame size is empty.".into());
            }
            let mut area = MFVideoArea::default();
            let bytes = std::slice::from_raw_parts_mut(
                (&mut area as *mut MFVideoArea).cast::<u8>(),
                size_of::<MFVideoArea>(),
            );
            let crop = match ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None) {
                Ok(()) => {
                    let (x, y) = (area.OffsetX.value.max(0) as usize, area.OffsetY.value.max(0) as usize);
                    let (w, h) = (area.Area.cx.max(0) as usize, area.Area.cy.max(0) as usize);
                    if w > 0 && h > 0 && x + w <= width && y + h <= height {
                        (x, y, w, h)
                    } else {
                        (0, 0, width, height)
                    }
                }
                Err(_) => (0, 0, width, height),
            };
            let stride = ty
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|s| (s as i32).unsigned_abs() as usize)
                .unwrap_or(width)
                .max(width);
            let limited_range = ty
                .GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE)
                .map(|r| r as i32 != MFNominalRange_0_255.0)
                .unwrap_or(true);
            Ok(Format { crop, surface_height: height, stride, limited_range })
        }
    }

    impl VideoSource for MfSource {
        fn fps(&self) -> f64 {
            self.fps
        }

        fn duration_secs(&self) -> Option<f64> {
            self.duration
        }

        fn next_frame(&mut self, f: &mut dyn FnMut(LumaFrame<'_>)) -> Result<bool, String> {
            let fail = |e: windows::core::Error| format!("Decoding the video failed: {}", e.message());
            loop {
                let mut flags = 0u32;
                let mut timestamp = 0i64;
                let mut sample = None;
                unsafe {
                    self.reader
                        .ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample))
                        .map_err(fail)?;
                }
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    let current = unsafe { self.reader.GetCurrentMediaType(VIDEO) }.map_err(fail)?;
                    self.format = read_format(&current)?;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(false);
                }
                // No sample: a stream tick (a gap), not the end.
                let Some(sample) = sample else { continue };
                let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(fail)?;
                let time_secs = timestamp as f64 / 1e7;
                let (x, y, w, h) = self.format.crop;
                let mut lend = |base: *const u8, stride: usize, len: usize| -> Result<(), String> {
                    let needed = (y + h - 1) * stride + x + w;
                    if base.is_null() || stride < x + w || len < needed {
                        return Err(format!(
                            "The decoder returned a {len}-byte picture; the format says it needs {needed}."
                        ));
                    }
                    // SAFETY: the buffer is locked for the duration of `f`.
                    let data = unsafe { std::slice::from_raw_parts(base, len) };
                    f(LumaFrame {
                        width: w,
                        height: h,
                        stride,
                        data: &data[y * stride + x..],
                        limited_range: self.format.limited_range,
                        time_secs,
                    });
                    Ok(())
                };
                if let Ok(two_d) = buffer.cast::<IMF2DBuffer>() {
                    let mut base = std::ptr::null_mut();
                    let mut pitch = 0i32;
                    unsafe { two_d.Lock2D(&mut base, &mut pitch) }.map_err(fail)?;
                    let stride = pitch.unsigned_abs() as usize;
                    let lent = if pitch < 0 {
                        Err("The decoder returned a bottom-up picture.".to_string())
                    } else {
                        lend(base, stride, stride * self.format.surface_height)
                    };
                    unsafe { two_d.Unlock2D() }.map_err(fail)?;
                    lent?;
                } else {
                    let mut base = std::ptr::null_mut();
                    let mut len = 0u32;
                    unsafe { buffer.Lock(&mut base, None, Some(&mut len)) }.map_err(fail)?;
                    let lent = lend(base, self.format.stride, len as usize);
                    unsafe { buffer.Unlock() }.map_err(fail)?;
                    lent?;
                }
                return Ok(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: usize, height: usize, pixel: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| pixel(x, y)).collect()
    }

    #[test]
    fn crops_to_four_by_three_and_quantizes() {
        // 16:9, full range: black left half, white right half, and a grey
        // band in the margins the 4:3 crop must cut away.
        let (w, h) = (640, 360);
        let data = frame(w, h, |x, _| match x {
            0..80 | 560.. => 128,
            80..320 => 0,
            _ => 255,
        });
        let mut out = vec![0u8; PIXELS];
        to_pack_frame(
            &LumaFrame { width: w, height: h, stride: w, data: &data, limited_range: false, time_secs: 0.0 },
            &mut out,
        );
        assert_eq!(out[0], 0, "the left margin is cropped away");
        assert_eq!(out[WIDTH - 1], 255, "the right margin is cropped away");
        assert_eq!(out[100 * WIDTH + 127], 0);
        assert_eq!(out[100 * WIDTH + 128], 255);
        assert!(out.iter().all(|v| v % 17 == 0), "every pixel is one of 16 levels");
    }

    #[test]
    fn studio_range_reaches_black_and_white() {
        let (w, h) = (320, 240);
        let data = frame(w, h, |x, _| if x < 160 { 16 } else { 235 });
        let mut out = vec![7u8; PIXELS];
        to_pack_frame(
            &LumaFrame { width: w, height: h, stride: w + 32, data: &pad(&data, w, h, 32), limited_range: true, time_secs: 0.0 },
            &mut out,
        );
        assert_eq!(out[0], 0);
        assert_eq!(out[WIDTH - 1], 255);
    }

    fn pad(data: &[u8], w: usize, h: usize, extra: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity((w + extra) * h);
        for row in data.chunks(w) {
            out.extend_from_slice(row);
            out.extend(std::iter::repeat_n(99, extra));
        }
        out
    }

    /// The real decoder on a real (synthetic) clip: a white bar moving right
    /// at 100 px/s across black, 480×360, 30 fps, 3 s, H.264 High. Made with
    /// `ffmpeg -f lavfi -i color=black:s=480x360:r=30:d=3 -f lavfi -i
    /// color=white:s=40x360:r=30:d=3 -filter_complex
    /// "[0][1]overlay=x=t*100:y=0,format=nv12" -c:v h264_qsv
    /// tests/fixtures/bad-apple-bar.mp4`.
    #[cfg(windows)]
    #[test]
    fn media_foundation_decodes_the_test_clip() {
        let clip = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/bad-apple-bar.mp4");
        let mut fractions = Vec::new();
        let bytes = convert(&clip, "bar", &mut |f| fractions.push(f), &AtomicBool::new(false))
            .expect("the clip converts");
        let pack = crate::badapple::Pack::parse(&bytes).expect("the pack parses");
        assert_eq!(pack.frames(), 90);
        assert!((pack.fps() - 30.0).abs() < 0.01, "{} fps", pack.fps());
        assert_eq!(fractions.last(), Some(&1.0));
        let mut grey = vec![0u8; PIXELS];
        pack.frame(45, &mut grey).unwrap();
        let row = &grey[HEIGHT / 2 * WIDTH..][..WIDTH];
        let lit: Vec<usize> = (0..WIDTH).filter(|&x| row[x] > 128).collect();
        // At 1.5 s the bar's left edge is at 150 of 480: column 80 of 256.
        assert!((78..=82).contains(&lit[0]), "bar starts at column {}", lit[0]);
        assert!((19..=23).contains(&lit.len()), "bar is {} columns wide", lit.len());
    }
}
