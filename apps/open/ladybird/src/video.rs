//! The video player's state, controls and frame blitters.
//!
//! VioletOS has no video decoder yet, so a player starts, says so and shows no
//! frame. A decoder has to be Rust, as everything in an app is: it would fill
//! `SharedMeta::frame` and move the positions, and read its file with
//! `net::fetch_range` (`net::resolve_youtube_stream` finds one of YouTube's).
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use violet::{Canvas, Rect};

use crate::url::Url;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub enum VideoSource {
    YouTube { id: String, title: String, author: String },
    DirectMp4 { url: Url, title: String },
}

#[derive(Clone)]
pub struct VideoFrame {
    pub w: usize,
    pub h: usize,
    pub px: Arc<Vec<u32>>,
}

#[derive(Clone)]
pub struct PlayerSnapshot {
    pub title: String,
    pub author: String,
    pub status: String,
    pub error: Option<String>,
    pub quality: String,
    pub frame: Option<VideoFrame>,
    pub frame_seq: u64,
    pub fps_x10: u32,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub buffered_ms: u32,
    pub paused: bool,
    pub ended: bool,
}

struct SharedMeta {
    title: String,
    author: String,
    status: String,
    error: Option<String>,
    quality: String,
    frame: Option<VideoFrame>,
    frame_seq: u64,
    fps_x10: u32,
}

pub struct VideoPlayer {
    meta: Arc<Mutex<SharedMeta>>,
    paused: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    position_ms: Arc<AtomicU32>,
    duration_ms: Arc<AtomicU32>,
    buffered_ms: Arc<AtomicU32>,
    seek_target_ms: Arc<AtomicI64>,
    audio_gen: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl VideoPlayer {
    pub fn start(source: VideoSource) -> Self {
        let (title, author) = match source {
            VideoSource::YouTube { title, author, .. } => (title, author),
            VideoSource::DirectMp4 { title, .. } => (title, String::new()),
        };
        Self {
            meta: Arc::new(Mutex::new(SharedMeta {
                title,
                author,
                status: String::new(),
                error: Some("VioletOS cannot play video yet.".into()),
                quality: String::new(),
                frame: None,
                frame_seq: 0,
                fps_x10: 0,
            })),
            paused: Arc::default(),
            ended: Arc::default(),
            position_ms: Arc::default(),
            duration_ms: Arc::default(),
            buffered_ms: Arc::default(),
            seek_target_ms: Arc::new(AtomicI64::new(-1)),
            audio_gen: Arc::new(AtomicU32::new(1)),
            stop: Arc::default(),
        }
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        let m = self.meta.lock().unwrap();
        PlayerSnapshot {
            title: m.title.clone(),
            author: m.author.clone(),
            status: m.status.clone(),
            error: m.error.clone(),
            quality: m.quality.clone(),
            frame: m.frame.clone(),
            frame_seq: m.frame_seq,
            fps_x10: m.fps_x10,
            position_ms: self.position_ms.load(Relaxed),
            duration_ms: self.duration_ms.load(Relaxed),
            buffered_ms: self.buffered_ms.load(Relaxed),
            paused: self.paused.load(Relaxed),
            ended: self.ended.load(Relaxed),
        }
    }

    pub fn toggle_pause(&self) {
        let was_paused = self.paused.load(Relaxed);
        self.set_paused(!was_paused);
    }

    pub fn set_paused(&self, pause: bool) {
        self.paused.store(pause, Relaxed);
        if pause {
            // Drop any queued tail PCM immediately so pause feels instant.
            self.audio_gen.fetch_add(1, Relaxed);
        } else if self.ended.load(Relaxed) {
            self.ended.store(false, Relaxed);
            self.seek_ms(0);
        }
    }

    pub fn seek_ms(&self, ms: u32) {
        let dur = self.duration_ms.load(Relaxed);
        if dur == 0 {
            return;
        }
        let clamped = if dur > 1000 { ms.min(dur - 500) } else { ms.min(dur) };
        self.ended.store(false, Relaxed);
        self.position_ms.store(clamped, Relaxed);
        self.audio_gen.fetch_add(1, Relaxed);
        self.seek_target_ms.store(clamped as i64, Relaxed);
    }

    pub fn seek_rel_ms(&self, delta: i64) {
        let cur = self.position_ms.load(Relaxed) as i64;
        let next = (cur + delta).max(0) as u32;
        self.seek_ms(next);
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.audio_gen.fetch_add(1, Relaxed);
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------------
// Fast clipped Portrait & 90° CW Landscape video frame blitters
// ---------------------------------------------------------------------------

/// Aspect-preserving portrait video blit into `dst` (zero per-pixel divisions, clipped).
pub fn blit_portrait(c: &mut Canvas, frame: &VideoFrame, dst: Rect) {
    c.fill(dst, 0xFF00_0000);
    if frame.w == 0 || frame.h == 0 || dst.is_empty() || frame.px.len() < frame.w * frame.h {
        return;
    }
    let dw = dst.width() as usize;
    let dh = dst.height() as usize;
    let (fit_w, fit_h) = if frame.w * dh >= frame.h * dw {
        (dw, ((frame.h * dw) / frame.w).max(1).min(dh))
    } else {
        (((frame.w * dh) / frame.h).max(1).min(dw), dh)
    };
    let ox = dst.x0 + ((dw - fit_w) / 2) as i32;
    let oy = dst.y0 + ((dh - fit_h) / 2) as i32;
    let clip = c.clip();
    let vis = Rect::new(ox, oy, ox + fit_w as i32, oy + fit_h as i32).intersect(clip);
    if vis.is_empty() {
        return;
    }
    let mut sx_lut = vec![0usize; fit_w];
    for x in 0..fit_w {
        sx_lut[x] = ((x * frame.w) / fit_w).min(frame.w - 1);
    }
    let cw = c.w;
    let x_start = (vis.x0 - ox) as usize;
    let x_end = (vis.x1 - ox) as usize;
    for dy in vis.y0..vis.y1 {
        let y = (dy - oy) as usize;
        let sy = ((y * frame.h) / fit_h).min(frame.h - 1);
        let src = &frame.px[sy * frame.w..(sy + 1) * frame.w];
        let row_off = dy as usize * cw + vis.x0 as usize;
        let dst_row = &mut c.px[row_off..row_off + (x_end - x_start)];
        for (px, &sx) in dst_row.iter_mut().zip(&sx_lut[x_start..x_end]) {
            *px = src[sx];
        }
    }
}

/// Fast L1-tiled 90-degree CW widescreen landscape blit into `bounds` (clipped).
pub fn blit_landscape(c: &mut Canvas, frame: &VideoFrame, bounds: Rect) -> Rect {
    c.fill(bounds, 0xFF00_0000);
    if frame.w == 0 || frame.h == 0 || bounds.is_empty() || frame.px.len() < frame.w * frame.h {
        return bounds;
    }
    let avail_w = bounds.width() as usize;
    let avail_h = bounds.height() as usize;
    let (rot_w, rot_h) = if frame.w * avail_w >= frame.h * avail_h {
        (((frame.h * avail_h) / frame.w).max(1).min(avail_w), avail_h)
    } else {
        (avail_w, ((frame.w * avail_w) / frame.h).max(1).min(avail_h))
    };
    let ox = bounds.x0 + ((avail_w - rot_w) / 2) as i32;
    let oy = bounds.y0 + ((avail_h - rot_h) / 2) as i32;
    let dst_rect = Rect::new(ox, oy, ox + rot_w as i32, oy + rot_h as i32);
    let vis = dst_rect.intersect(c.clip());
    if vis.is_empty() {
        return dst_rect;
    }

    let mut sy_lut = vec![0usize; rot_w];
    for dx in 0..rot_w {
        sy_lut[dx] = frame.h - 1 - ((dx * frame.h) / rot_w).min(frame.h - 1);
    }
    let mut sx_lut = vec![0usize; rot_h];
    for dy in 0..rot_h {
        sx_lut[dy] = ((dy * frame.w) / rot_h).min(frame.w - 1);
    }

    let cw = c.w;
    let fw = frame.w;
    let fpx = &frame.px;
    let x0 = (vis.x0 - ox) as usize;
    let x1 = (vis.x1 - ox) as usize;
    let y0 = (vis.y0 - oy) as usize;
    let y1 = (vis.y1 - oy) as usize;
    const T: usize = 16;
    let mut ty = y0;
    while ty < y1 {
        let ty_end = (ty + T).min(y1);
        let mut tx = x0;
        while tx < x1 {
            let tx_end = (tx + T).min(x1);
            for dy in ty..ty_end {
                let sx = sx_lut[dy];
                let dst_y = (oy as usize) + dy;
                let dst_row = &mut c.px[dst_y * cw + (ox as usize) + tx..dst_y * cw + (ox as usize) + tx_end];
                for (k, px) in dst_row.iter_mut().enumerate() {
                    let sy = sy_lut[tx + k];
                    *px = fpx[sy * fw + sx];
                }
            }
            tx += T;
        }
        ty += T;
    }
    dst_rect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_and_landscape_blit_respect_clip_and_aspect() {
        let mut c = Canvas::new(100, 200);
        let frame = VideoFrame {
            w: 16,
            h: 9,
            px: Arc::new(vec![0xffff_0000; 16 * 9]),
        };
        blit_portrait(&mut c, &frame, Rect::new(0, 20, 100, 120));
        // Center pixel must be red, top letterbox bar black.
        assert_eq!(c.get(50, 70), 0xffff_0000);
        assert_eq!(c.get(50, 21), 0xff00_0000);

        let rot = blit_landscape(&mut c, &frame, Rect::new(0, 0, 100, 200));
        assert!(!rot.is_empty());
        assert_eq!(c.get(50, 100), 0xffff_0000);
    }
}
