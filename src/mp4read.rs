//! Small MP4 reader for LeanClip's own clips: the track list, each sample's
//! place in the file, and the raw sample descriptions, so the clip viewer can
//! decode the audio tracks and "Save copy" can reuse the video untouched.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub struct Track {
    pub is_video: bool,
    /// Handler name ("All audio", "Game", ...).
    pub name: String,
    pub timescale: u32,
    pub durations: Vec<u32>,
    pub sizes: Vec<u32>,
    pub offsets: Vec<u64>,
    /// 1-based keyframe numbers (empty = every sample is a keyframe).
    pub sync: Vec<u32>,
    /// The whole stsd box, header included.
    pub stsd: Vec<u8>,
    /// Empty time before the first sample (edit list), milliseconds.
    pub delay_ms: u32,
    pub width: u32,
    pub height: u32,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a clip LeanClip can read ({what})"))
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).unwrap_or(0)
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map(|s| u64::from_be_bytes(s.try_into().unwrap())).unwrap_or(0)
}

/// Child boxes of `b`: (type, body, whole box).
fn boxes(b: &[u8]) -> Vec<([u8; 4], &[u8], &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= b.len() {
        let mut size = u32_at(b, i) as usize;
        let name: [u8; 4] = b[i + 4..i + 8].try_into().unwrap();
        let mut head = 8;
        if size == 1 {
            size = u64_at(b, i + 8) as usize;
            head = 16;
        } else if size == 0 {
            size = b.len() - i;
        }
        if size < head || i + size > b.len() {
            break;
        }
        out.push((name, &b[i + head..i + size], &b[i..i + size]));
        i += size;
    }
    out
}

fn child<'a>(b: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(b).into_iter().find(|x| &x.0 == name).map(|x| x.1)
}

fn path<'a>(b: &'a [u8], names: &[&[u8; 4]]) -> Option<&'a [u8]> {
    let mut cur = b;
    for n in names {
        cur = child(cur, n)?;
    }
    Some(cur)
}

/// The moov box, wherever it is in the file.
fn read_moov(f: &mut File) -> io::Result<Vec<u8>> {
    let len = f.metadata()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8])?;
        let mut size = u32_at(&h, 0) as u64;
        let mut head = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16])?;
            size = u64_at(&h, 8);
            head = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < head {
            break;
        }
        if &h[4..8] == b"moov" {
            if size > 64 << 20 {
                return Err(bad("index too big"));
            }
            let mut body = vec![0u8; (size - head) as usize];
            f.read_exact(&mut body)?;
            return Ok(body);
        }
        pos += size;
    }
    Err(bad("no index"))
}

pub fn read(file: &Path) -> io::Result<Vec<Track>> {
    let mut f = File::open(file)?;
    let moov = read_moov(&mut f)?;
    let mvhd = child(&moov, b"mvhd").ok_or_else(|| bad("no mvhd"))?;
    let movie_scale = if mvhd.first() == Some(&1) { u32_at(mvhd, 20) } else { u32_at(mvhd, 12) }.max(1);
    let mut out = Vec::new();
    for (name, trak, _) in boxes(&moov) {
        if &name != b"trak" {
            continue;
        }
        let Some(mdia) = child(trak, b"mdia") else { continue };
        let Some(hdlr) = child(mdia, b"hdlr") else { continue };
        let kind = hdlr.get(8..12).unwrap_or(b"");
        let is_video = kind == b"vide";
        if !is_video && kind != b"soun" {
            continue;
        }
        let hname = hdlr.get(24..).unwrap_or(b"");
        let hname = &hname[..hname.iter().position(|&c| c == 0).unwrap_or(hname.len())];
        let tkhd = child(trak, b"tkhd").unwrap_or(b"");
        let (width, height) = if tkhd.len() >= 8 { (u32_at(tkhd, tkhd.len() - 8) >> 16, u32_at(tkhd, tkhd.len() - 4) >> 16) } else { (0, 0) };
        let mdhd = child(mdia, b"mdhd").ok_or_else(|| bad("no mdhd"))?;
        let timescale = if mdhd.first() == Some(&1) { u32_at(mdhd, 20) } else { u32_at(mdhd, 12) }.max(1);
        let stbl = path(mdia, &[b"minf", b"stbl"]).ok_or_else(|| bad("no sample table"))?;
        let stsd = boxes(stbl).into_iter().find(|x| &x.0 == b"stsd").map(|x| x.2.to_vec()).ok_or_else(|| bad("no stsd"))?;

        let stsz = child(stbl, b"stsz").ok_or_else(|| bad("no stsz"))?;
        let (fixed, count) = (u32_at(stsz, 4), u32_at(stsz, 8) as usize);
        let sizes: Vec<u32> = (0..count).map(|i| if fixed != 0 { fixed } else { u32_at(stsz, 12 + i * 4) }).collect();

        let mut durations = Vec::with_capacity(count);
        if let Some(stts) = child(stbl, b"stts") {
            for e in 0..u32_at(stts, 4) as usize {
                let (n, d) = (u32_at(stts, 8 + e * 8), u32_at(stts, 12 + e * 8));
                durations.extend(std::iter::repeat_n(d, n as usize));
            }
        }
        durations.resize(count, *durations.last().unwrap_or(&1));

        let chunks: Vec<u64> = if let Some(stco) = child(stbl, b"stco") {
            (0..u32_at(stco, 4) as usize).map(|i| u32_at(stco, 8 + i * 4) as u64).collect()
        } else if let Some(co64) = child(stbl, b"co64") {
            (0..u32_at(co64, 4) as usize).map(|i| u64_at(co64, 8 + i * 8)).collect()
        } else {
            return Err(bad("no chunk offsets"));
        };
        // stsc: (first chunk, samples per chunk) runs.
        let stsc = child(stbl, b"stsc").ok_or_else(|| bad("no stsc"))?;
        let runs: Vec<(usize, usize)> = (0..u32_at(stsc, 4) as usize).map(|e| (u32_at(stsc, 8 + e * 12) as usize, u32_at(stsc, 12 + e * 12) as usize)).collect();
        let mut offsets = Vec::with_capacity(count);
        let mut s = 0usize;
        for (ci, &base) in chunks.iter().enumerate() {
            let per = runs.iter().rev().find(|r| r.0 <= ci + 1).map(|r| r.1).unwrap_or(1);
            let mut off = base;
            for _ in 0..per {
                if s >= count {
                    break;
                }
                offsets.push(off);
                off += sizes[s] as u64;
                s += 1;
            }
        }
        if offsets.len() != count {
            return Err(bad("sample table mismatch"));
        }

        let sync = child(stbl, b"stss").map(|b| (0..u32_at(b, 4) as usize).map(|i| u32_at(b, 8 + i * 4)).collect()).unwrap_or_default();

        // An empty edit (media time -1) at the start is a delay.
        let mut delay_ms = 0;
        if let Some(elst) = path(trak, &[b"edts", b"elst"]) {
            let v1 = elst.first() == Some(&1);
            if u32_at(elst, 4) > 0 {
                let (dur, mt) = if v1 { (u64_at(elst, 8), u64_at(elst, 16) as i64) } else { (u32_at(elst, 8) as u64, u32_at(elst, 12) as i32 as i64) };
                if mt == -1 {
                    delay_ms = (dur * 1000 / movie_scale as u64) as u32;
                }
            }
        }
        out.push(Track {
            is_video,
            name: String::from_utf8_lossy(hname).trim().to_string(),
            timescale,
            durations,
            sizes,
            offsets,
            sync,
            stsd,
            delay_ms,
            width,
            height,
        });
    }
    if !out.iter().any(|t| t.is_video) {
        return Err(bad("no video"));
    }
    Ok(out)
}

/// Read samples of one track, in order, from an open file.
pub fn sample(f: &mut File, t: &Track, i: usize, buf: &mut Vec<u8>) -> io::Result<()> {
    buf.resize(t.sizes[i] as usize, 0);
    f.seek(SeekFrom::Start(t.offsets[i]))?;
    f.read_exact(buf)
}

/// Decode an AAC track to 48 kHz stereo i16, starting at clip time 0
/// (its delay is filled with silence).
pub unsafe fn decode_track(f: &mut File, t: &Track) -> windows::core::Result<Vec<i16>> {
    let dec = crate::aac::Decoder::new()?;
    let lead = t.delay_ms as usize * 48 * 2;
    let total: u64 = t.durations.iter().map(|&d| d as u64).sum::<u64>() * 48_000 / t.timescale as u64;
    let mut pcm: Vec<i16> = Vec::with_capacity(lead + total as usize * 2 + 4096);
    pcm.resize(lead, 0);
    let mut buf = Vec::new();
    let mut tmp: Vec<f32> = Vec::with_capacity(4096);
    for i in 0..t.sizes.len() {
        if sample(f, t, i, &mut buf).is_err() {
            break;
        }
        tmp.clear();
        dec.decode(&buf, &mut tmp)?;
        pcm.extend(tmp.iter().map(|&v| (v.clamp(-1.0, 1.0) * 32767.0) as i16));
    }
    Ok(pcm)
}
