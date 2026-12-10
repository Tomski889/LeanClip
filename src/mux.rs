//! Minimal MP4 (ISO BMFF) writer: one H.264/H.265 track + AAC-LC tracks
//! (track 0 the full mix, enabled; the rest one source each, named, in the
//! same alternate group so normal players only play the mix),
//! moov placed before mdat ("faststart"). Samples are streamed straight from
//! the ring-buffer packets, so saving does not duplicate the clip in RAM.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::ring::{Packet, VideoInfo};

const VTS: u32 = 90_000; // video timescale
const ATS: u32 = 48_000; // audio timescale
const MTS: u32 = 1_000; // movie timescale

/// Split an Annex B byte stream into NAL units (without start codes).
pub fn nals(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let n = data.len();
    let mut i = 0;
    let mut start: Option<usize> = None;
    while i + 3 <= n {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if let Some(s) = start {
                let mut e = i;
                while e > s && data[e - 1] == 0 {
                    e -= 1;
                }
                if e > s {
                    out.push(&data[s..e]);
                }
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        if s < n {
            out.push(&data[s..]);
        }
    } else if !data.is_empty() {
        // Not Annex B: treat whole buffer as one NAL.
        out.push(data);
    }
    out
}

/// Parameter sets and access-unit delimiters live in the sample entry, not the samples.
fn keep_nal(nal: &[u8], hevc: bool) -> bool {
    if hevc {
        !matches!((nal[0] >> 1) & 0x3f, 32..=35)
    } else {
        !matches!(nal[0] & 0x1f, 7 | 8 | 9)
    }
}

fn avcc_size(data: &[u8], hevc: bool) -> u32 {
    nals(data).iter().filter(|n| keep_nal(n, hevc)).map(|n| 4 + n.len() as u32).sum()
}

/// Remove emulation-prevention bytes (00 00 03 -> 00 00).
fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// HEVCDecoderConfigurationRecord for 8-bit 4:2:0 (what we encode).
fn hvcc(info: &VideoInfo) -> Vec<u8> {
    let r = rbsp(&info.sps);
    // r[0..2] NAL header, r[2] vps id / max sub layers / nesting, r[3..15] general profile_tier_level.
    let mut ptl = [0u8; 12];
    if r.len() >= 15 {
        ptl.copy_from_slice(&r[3..15]);
    } else {
        ptl[0] = 1; // Main
        ptl[11] = 153; // level 5.1
    }
    let mut b = B::new();
    b.u8(1).bytes(&ptl[0..1]).bytes(&ptl[1..5]).bytes(&ptl[5..11]).u8(ptl[11]);
    b.u16(0xf000).u8(0xfc).u8(0xfd).u8(0xf8).u8(0xf8).u16(0);
    b.u8(0x0f); // constantFrameRate 0, 1 temporal layer, nested, 4-byte lengths
    b.u8(3);
    for (t, nal) in [(32u8, &info.vps), (33, &info.sps), (34, &info.pps)] {
        b.u8(0x80 | t).u16(1).u16(nal.len() as u16).bytes(nal);
    }
    b.0
}

struct B(Vec<u8>);
impl B {
    fn new() -> Self { B(Vec::with_capacity(256)) }
    fn u8(&mut self, v: u8) -> &mut Self { self.0.push(v); self }
    fn u16(&mut self, v: u16) -> &mut Self { self.0.extend_from_slice(&v.to_be_bytes()); self }
    fn u32(&mut self, v: u32) -> &mut Self { self.0.extend_from_slice(&v.to_be_bytes()); self }
    fn i32(&mut self, v: i32) -> &mut Self { self.0.extend_from_slice(&v.to_be_bytes()); self }
    fn bytes(&mut self, v: &[u8]) -> &mut Self { self.0.extend_from_slice(v); self }
    fn zeros(&mut self, n: usize) -> &mut Self { self.0.resize(self.0.len() + n, 0); self }
    fn full(&mut self, ver: u8, flags: u32) -> &mut Self { self.u32(((ver as u32) << 24) | flags) }
    fn matrix(&mut self) -> &mut Self {
        for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            self.u32(v);
        }
        self
    }
}

fn bx(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(body.len() + 8);
    v.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    v.extend_from_slice(name);
    v.extend_from_slice(body);
    v
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

pub(crate) struct Track {
    pub is_video: bool,
    /// Handler name: shown as the track's name ("Game", "Discord", ...).
    pub name: String,
    /// Played by normal players (video and the full mix).
    pub enabled: bool,
    /// A ready-made sample description (copied from another file).
    pub raw_stsd: Option<Vec<u8>>,
    pub timescale: u32,
    pub durations: Vec<u32>,
    pub sizes: Vec<u32>,
    pub offsets: Vec<u32>,
    pub sync: Vec<u32>, // 1-based, video only
    /// Delay from clip start before this track's first sample, movie timescale.
    pub start_delay_ms: u32,
}

impl Track {
    fn media_duration(&self) -> u64 {
        self.durations.iter().map(|&d| d as u64).sum()
    }
    fn movie_duration(&self) -> u32 {
        (self.media_duration() * MTS as u64 / self.timescale as u64) as u32 + self.start_delay_ms
    }
}

fn stts(durs: &[u32]) -> Vec<u8> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in durs {
        match runs.last_mut() {
            Some((c, dd)) if *dd == d => *c += 1,
            _ => runs.push((1, d)),
        }
    }
    let mut b = B::new();
    b.full(0, 0).u32(runs.len() as u32);
    for (c, d) in runs {
        b.u32(c).u32(d);
    }
    bx(b"stts", &b.0)
}

fn trak(t: &Track, id: u32, info: &VideoInfo, movie_dur: u32) -> Vec<u8> {
    let tkhd = {
        let mut b = B::new();
        b.full(0, if t.enabled { 3 } else { 2 }).u32(0).u32(0).u32(id).u32(0).u32(t.movie_duration()).zeros(8);
        b.u16(0).u16(if t.is_video { 0 } else { 1 });
        b.u16(if t.is_video { 0 } else { 0x0100 }).u16(0).matrix();
        if t.is_video {
            b.u32(info.width << 16).u32(info.height << 16);
        } else {
            b.u32(0).u32(0);
        }
        bx(b"tkhd", &b.0)
    };
    let _ = movie_dur;
    let edts = {
        let mut b = B::new();
        let entries = if t.start_delay_ms > 0 { 2 } else { 1 };
        b.full(0, 0).u32(entries);
        if t.start_delay_ms > 0 {
            b.u32(t.start_delay_ms).i32(-1).u32(0x0001_0000);
        }
        let media_ms = (t.media_duration() * MTS as u64 / t.timescale as u64) as u32;
        b.u32(media_ms).i32(0).u32(0x0001_0000);
        bx(b"edts", &bx(b"elst", &b.0))
    };
    let mdhd = {
        let mut b = B::new();
        b.full(0, 0).u32(0).u32(0).u32(t.timescale).u32(t.media_duration() as u32).u16(0x55c4).u16(0);
        bx(b"mdhd", &b.0)
    };
    let hdlr = {
        let mut b = B::new();
        b.full(0, 0).u32(0).bytes(if t.is_video { b"vide" } else { b"soun" }).zeros(12);
        b.bytes(t.name.as_bytes()).u8(0);
        bx(b"hdlr", &b.0)
    };
    let xmhd = if t.is_video {
        let mut b = B::new();
        b.full(0, 1).zeros(8);
        bx(b"vmhd", &b.0)
    } else {
        let mut b = B::new();
        b.full(0, 0).u32(0);
        bx(b"smhd", &b.0)
    };
    let dinf = {
        let mut url = B::new();
        url.full(0, 1);
        let mut b = B::new();
        b.full(0, 0).u32(1).bytes(&bx(b"url ", &url.0));
        bx(b"dinf", &bx(b"dref", &b.0))
    };
    let entry = if t.is_video {
        let sps = &info.sps;
        let mut c = B::new();
        c.u8(1).u8(sps.get(1).copied().unwrap_or(100)).u8(sps.get(2).copied().unwrap_or(0)).u8(sps.get(3).copied().unwrap_or(40));
        c.u8(0xff).u8(0xe1).u16(sps.len() as u16).bytes(sps).u8(1).u16(info.pps.len() as u16).bytes(&info.pps);
        let profile = sps.get(1).copied().unwrap_or(100);
        if matches!(profile, 100 | 110 | 122 | 144) {
            c.u8(0xfd).u8(0xf8).u8(0xf8).u8(0);
        }
        let config = if info.hevc { bx(b"hvcC", &hvcc(info)) } else { bx(b"avcC", &c.0) };
        let mut b = B::new();
        b.zeros(6).u16(1).u16(0).u16(0).zeros(12);
        b.u16(info.width as u16).u16(info.height as u16).u32(0x0048_0000).u32(0x0048_0000).u32(0).u16(1);
        let mut name = [0u8; 32];
        let n: &[u8] = if info.hevc { b"LeanClip H.265" } else { b"LeanClip H.264" };
        name[0] = n.len() as u8;
        name[1..=n.len()].copy_from_slice(n);
        b.bytes(&name).u16(0x18).u16(0xffff).bytes(&config);
        bx(if info.hevc { b"hvc1" } else { b"avc1" }, &b.0)
    } else {
        // AAC-LC, 48 kHz, stereo: AudioSpecificConfig = 0x11 0x90
        let asc = [0x11u8, 0x90];
        let mut dsi = B::new();
        dsi.u8(0x05).u8(asc.len() as u8).bytes(&asc);
        let mut dcd = B::new();
        dcd.u8(0x40).u8(0x15).u8(0).u16(0).u32(192_000).u32(192_000).bytes(&dsi.0);
        let mut es = B::new();
        es.u16(2).u8(0).u8(0x04).u8(dcd.0.len() as u8).bytes(&dcd.0).u8(0x06).u8(1).u8(0x02);
        let mut esd = B::new();
        esd.full(0, 0).u8(0x03).u8(es.0.len() as u8).bytes(&es.0);
        let esds = bx(b"esds", &esd.0);
        let mut b = B::new();
        b.zeros(6).u16(1).zeros(8).u16(2).u16(16).u16(0).u16(0).u32(ATS << 16).bytes(&esds);
        bx(b"mp4a", &b.0)
    };
    let stsd = if let Some(raw) = &t.raw_stsd {
        raw.clone()
    } else {
        let mut b = B::new();
        b.full(0, 0).u32(1).bytes(&entry);
        bx(b"stsd", &b.0)
    };
    let stss = if t.is_video {
        let mut b = B::new();
        b.full(0, 0).u32(t.sync.len() as u32);
        for &s in &t.sync {
            b.u32(s);
        }
        bx(b"stss", &b.0)
    } else {
        Vec::new()
    };
    let stsc = {
        let mut b = B::new();
        b.full(0, 0).u32(1).u32(1).u32(1).u32(1);
        bx(b"stsc", &b.0)
    };
    let stsz = {
        let mut b = B::new();
        b.full(0, 0).u32(0).u32(t.sizes.len() as u32);
        for &s in &t.sizes {
            b.u32(s);
        }
        bx(b"stsz", &b.0)
    };
    let stco = {
        let mut b = B::new();
        b.full(0, 0).u32(t.offsets.len() as u32);
        for &o in &t.offsets {
            b.u32(o);
        }
        bx(b"stco", &b.0)
    };
    let stbl = bx(b"stbl", &cat(&[stsd, stts(&t.durations), stss, stsc, stsz, stco]));
    let minf = bx(b"minf", &cat(&[xmhd, dinf, stbl]));
    let mdia = bx(b"mdia", &cat(&[mdhd, hdlr, minf]));
    bx(b"trak", &cat(&[tkhd, edts, mdia]))
}

fn moov(tracks: &[Track], info: &VideoInfo) -> Vec<u8> {
    let dur = tracks.iter().map(|t| t.movie_duration()).max().unwrap_or(0);
    let mut b = B::new();
    b.full(0, 0).u32(0).u32(0).u32(MTS).u32(dur).u32(0x0001_0000).u16(0x0100).zeros(10).matrix().zeros(24);
    b.u32(tracks.len() as u32 + 1);
    let mut parts = vec![bx(b"mvhd", &b.0)];
    for (i, t) in tracks.iter().enumerate() {
        parts.push(trak(t, i as u32 + 1, info, dur));
    }
    bx(b"moov", &cat(&parts))
}

pub(crate) fn audio_track(name: &str, enabled: bool, sizes: Vec<u32>, start_delay_ms: u32) -> Track {
    Track {
        is_video: false,
        name: name.to_string(),
        enabled,
        raw_stsd: None,
        timescale: ATS,
        durations: vec![1024; sizes.len()],
        sizes,
        offsets: vec![],
        sync: vec![],
        start_delay_ms,
    }
}

/// Write `tracks` (video first). `order` lists (track, sample) in file order;
/// `body` writes one sample's bytes, which must match its size in the track.
pub(crate) fn write_core(
    path: &Path,
    info: &VideoInfo,
    mut tracks: Vec<Track>,
    order: &[(usize, usize)],
    body: &mut dyn FnMut(usize, usize, &mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let ftyp = {
        let mut b = B::new();
        b.bytes(b"isom").u32(0x200).bytes(b"isom").bytes(b"iso2").bytes(b"avc1").bytes(b"mp41");
        bx(b"ftyp", &b.0)
    };
    let assign = |tracks: &mut Vec<Track>, base: u64| -> u64 {
        for t in tracks.iter_mut() {
            t.offsets = vec![0; t.sizes.len()];
        }
        let mut off = base;
        for &(ti, si) in order {
            tracks[ti].offsets[si] = off as u32;
            off += tracks[ti].sizes[si] as u64;
        }
        off
    };
    assign(&mut tracks, 0);
    let moov_len = moov(&tracks, info).len() as u64;
    let mdat_start = ftyp.len() as u64 + moov_len;
    let end = assign(&mut tracks, mdat_start + 8);
    if end > u32::MAX as u64 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "clip is larger than 4 GB"));
    }
    let moov_box = moov(&tracks, info);
    debug_assert_eq!(moov_box.len() as u64, moov_len);

    let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
    w.write_all(&ftyp)?;
    w.write_all(&moov_box)?;
    w.write_all(&((end - mdat_start) as u32).to_be_bytes())?;
    w.write_all(b"mdat")?;
    for &(ti, si) in order {
        body(ti, si, &mut w)?;
    }
    w.flush()?;
    Ok(())
}

/// `video` must start with a keyframe. Audio packets are clipped to the video span;
/// `names[i]` names audio track i (track 0 is the full mix).
pub fn write_mp4(path: &Path, info: &VideoInfo, video: &[Packet], audio: &[Packet], names: &[String]) -> io::Result<()> {
    if video.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no video"));
    }
    let t0 = video[0].ts;
    let frame = (VTS / info.fps.max(1)) as i64;

    // Video timing on a 90 kHz grid, strictly increasing.
    let mut vt: Vec<i64> = Vec::with_capacity(video.len());
    for p in video {
        let mut t = (p.ts - t0) * 9 / 1000;
        if let Some(&prev) = vt.last() {
            if t <= prev {
                t = prev + 1;
            }
        }
        vt.push(t);
    }
    let vend_100ns = t0 + (vt.last().unwrap() + frame) * 1000 / 9;
    let mut vtrack = Track {
        is_video: true,
        name: "VideoHandler".into(),
        enabled: true,
        raw_stsd: None,
        timescale: VTS,
        durations: vec![],
        sizes: vec![],
        offsets: vec![],
        sync: vec![],
        start_delay_ms: 0,
    };
    for i in 0..video.len() {
        let d = if i + 1 < vt.len() { vt[i + 1] - vt[i] } else { frame };
        vtrack.durations.push(d.max(1) as u32);
        vtrack.sizes.push(avcc_size(&video[i].data, info.hevc));
        if video[i].key {
            vtrack.sync.push(i as u32 + 1);
        }
    }

    // Audio tracks that have packets inside the clip, in track order.
    let ntracks = audio.iter().map(|p| p.track as usize + 1).max().unwrap_or(0);
    let mut groups: Vec<Vec<&Packet>> = Vec::new();
    for t in 0..ntracks {
        let g: Vec<&Packet> = audio.iter().filter(|p| p.track as usize == t && p.ts >= t0 && p.ts < vend_100ns).collect();
        if !g.is_empty() {
            groups.push(g);
        }
    }
    let mut tracks = vec![vtrack];
    for g in &groups {
        let idx = g[0].track as usize;
        let name = names.get(idx).cloned().unwrap_or_else(|| if idx == 0 { "All audio".into() } else { format!("Audio {}", idx + 1) });
        let enabled = idx == 0 || groups.len() == 1;
        let delay = ((g[0].ts - t0) / 10_000) as u32;
        tracks.push(audio_track(&name, enabled, g.iter().map(|p| p.data.len() as u32).collect(), delay));
    }

    // Interleave by timestamp: (track, index).
    let mut order: Vec<(i64, usize, usize)> = Vec::with_capacity(video.len() + audio.len());
    order.extend(video.iter().enumerate().map(|(i, p)| (p.ts, 0, i)));
    for (gi, g) in groups.iter().enumerate() {
        order.extend(g.iter().enumerate().map(|(i, p)| (p.ts, gi + 1, i)));
    }
    order.sort_by_key(|&(ts, t, i)| (ts, t, i));
    let order: Vec<(usize, usize)> = order.into_iter().map(|(_, t, i)| (t, i)).collect();

    write_core(path, info, tracks, &order, &mut |ti, si, w| {
        if ti == 0 {
            for n in nals(&video[si].data).into_iter().filter(|n| keep_nal(n, info.hevc)) {
                w.write_all(&(n.len() as u32).to_be_bytes())?;
                w.write_all(n)?;
            }
            Ok(())
        } else {
            w.write_all(&groups[ti - 1][si].data)
        }
    })
}
