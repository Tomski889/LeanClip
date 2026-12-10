//! The replay buffer: already-encoded packets only (never raw frames).
//! Memory use is roughly bitrate x clip length, plus one GOP of slack.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Packet {
    /// Presentation time, 100 ns units on the shared QPC clock.
    pub ts: i64,
    pub key: bool,
    /// Audio track index (0 for video).
    pub track: u8,
    /// Video: Annex B H.264/H.265 access unit. Audio: one raw AAC frame (1024 samples).
    pub data: Arc<[u8]>,
}

#[derive(Clone, Default)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub hevc: bool,
    /// HEVC only.
    pub vps: Vec<u8>,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

#[derive(Default)]
pub struct Buffer {
    pub video: VecDeque<Packet>,
    pub audio: VecDeque<Packet>,
    pub video_bytes: usize,
    pub audio_bytes: usize,
    /// How much history to keep, 100 ns units.
    pub keep: i64,
    pub info: Option<VideoInfo>,
    pub has_audio: bool,
    /// Names of the audio tracks, by `Packet::track`. Track 0 is the full mix.
    pub audio_names: Vec<String>,
    /// Timestamp of the newest keyframe.
    pub last_key: i64,
}

pub type Shared = Arc<Mutex<Buffer>>;

pub fn new_shared(keep_secs: u32) -> Shared {
    Arc::new(Mutex::new(Buffer { keep: keep_secs as i64 * 10_000_000, ..Default::default() }))
}

impl Buffer {
    pub fn push_video(&mut self, p: Packet) {
        self.video_bytes += p.data.len();
        if p.key {
            self.last_key = p.ts;
        }
        let newest = p.ts;
        self.video.push_back(p);
        // Drop whole GOPs from the front while the *next* keyframe is still
        // older than the cut, so the clip can always start on a keyframe.
        let cut = newest - self.keep;
        loop {
            let next_key = self.video.iter().skip(1).position(|q| q.key).map(|i| i + 1);
            match next_key {
                Some(k) if self.video[k].ts <= cut => {
                    for q in self.video.drain(..k) {
                        self.video_bytes -= q.data.len();
                    }
                }
                _ => break,
            }
        }
        self.trim_audio();
    }

    pub fn push_audio(&mut self, p: Packet) {
        self.audio_bytes += p.data.len();
        self.audio.push_back(p);
        self.trim_audio();
    }

    fn trim_audio(&mut self) {
        let newest = self.audio.back().map(|p| p.ts).unwrap_or(0);
        // Keep audio back to the oldest video packet, but never more than keep+2s:
        // a still screen sends no frames, so the oldest frame can be minutes old.
        let cap = newest - self.keep - 20_000_000;
        let floor = match self.video.front() {
            Some(v) => (v.ts - 1_000_000).max(cap),
            None => cap,
        };
        while let Some(f) = self.audio.front() {
            if f.ts < floor {
                self.audio_bytes -= f.data.len();
                self.audio.pop_front();
            } else {
                break;
            }
        }
    }
}
