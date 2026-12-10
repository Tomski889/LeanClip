//! Windows' built-in AAC-LC encoder and decoder MFTs, 48 kHz stereo.
//! The encoder is used while recording and when saving a mixed copy; the
//! decoder is used by the clip viewer and the mixed copy.

use std::mem::ManuallyDrop;

use windows::core::Result;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};

pub const RATE: u32 = 48_000;

pub struct Encoder {
    t: IMFTransform,
    out_size: u32,
}

impl Encoder {
    /// `bytes_per_sec`: 12000, 16000, 20000 or 24000 (96-192 kbit/s).
    pub unsafe fn new(bytes_per_sec: u32) -> Result<Encoder> {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_PCM };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
        let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), Some(&output), &mut acts, &mut n)?;
        let list: Vec<IMFActivate> = if acts.is_null() {
            vec![]
        } else {
            let v = std::slice::from_raw_parts_mut(acts, n as usize).iter_mut().filter_map(|a| a.take()).collect();
            CoTaskMemFree(Some(acts as _));
            v
        };
        let act = list.first().ok_or_else(|| windows::core::Error::from_hresult(MF_E_TOPO_CODEC_NOT_FOUND))?;
        let t: IMFTransform = act.ActivateObject()?;

        let it = MFCreateMediaType()?;
        it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        it.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        it.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        it.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        it.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        it.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        it.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * 4)?;
        t.SetInputType(0, &it, 0)?;

        let ot = MFCreateMediaType()?;
        ot.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        ot.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        ot.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        ot.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        ot.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        ot.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_sec)?;
        ot.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        ot.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        t.SetOutputType(0, &ot, 0)?;

        t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let info = t.GetOutputStreamInfo(0)?;
        Ok(Encoder { t, out_size: info.cbSize.max(2048) })
    }

    /// Interleaved stereo 16-bit PCM.
    pub unsafe fn feed(&self, pcm: &[i16], ts: i64) -> Result<()> {
        let bytes = (pcm.len() * 2) as u32;
        let mb = MFCreateMemoryBuffer(bytes)?;
        let mut p = std::ptr::null_mut();
        mb.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, bytes as usize);
        mb.Unlock()?;
        mb.SetCurrentLength(bytes)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&mb)?;
        s.SetSampleTime(ts)?;
        s.SetSampleDuration((pcm.len() as i64 / 2) * 10_000_000 / RATE as i64)?;
        self.t.ProcessInput(0, &s, 0)
    }

    /// Hand every finished AAC frame (1024 samples each) to `sink`.
    pub unsafe fn drain(&self, sink: &mut dyn FnMut(&[u8])) -> Result<()> {
        loop {
            let mb = MFCreateMemoryBuffer(self.out_size)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&mb)?;
            let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(Some(s)), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.t.ProcessOutput(0, &mut out, &mut status);
            let _s = ManuallyDrop::take(&mut out[0].pSample);
            let _e = ManuallyDrop::take(&mut out[0].pEvents);
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e),
            }
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            mb.Lock(&mut p, None, Some(&mut len))?;
            if len > 0 {
                sink(std::slice::from_raw_parts(p, len as usize));
            }
            mb.Unlock()?;
        }
    }

    /// Flush the last partial frame at the end of a file.
    pub unsafe fn finish(&self, sink: &mut dyn FnMut(&[u8])) -> Result<()> {
        let _ = self.t.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        self.drain(sink)
    }
}

pub struct Decoder {
    t: IMFTransform,
    float: bool,
    provides: bool,
    out_size: u32,
}

impl Decoder {
    /// Raw AAC-LC frames, 48 kHz stereo (what LeanClip writes).
    pub unsafe fn new() -> Result<Decoder> {
        let t: IMFTransform = CoCreateInstance(&CLSID_MSAACDecMFT, None, CLSCTX_INPROC_SERVER)?;
        let it = MFCreateMediaType()?;
        it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        it.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        it.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        it.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        it.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        it.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        // HEAACWAVEINFO tail (payload type, profile, struct type, reserved) + AudioSpecificConfig.
        let ud: [u8; 14] = [0, 0, 0x29, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x90];
        it.SetBlob(&MF_MT_USER_DATA, &ud)?;
        t.SetInputType(0, &it, 0)?;
        let mut float = false;
        let mut chosen = None;
        let mut i = 0;
        while let Ok(ty) = t.GetOutputAvailableType(0, i) {
            let sub = ty.GetGUID(&MF_MT_SUBTYPE)?;
            if sub == MFAudioFormat_Float {
                float = true;
                chosen = Some(ty);
                break;
            }
            if sub == MFAudioFormat_PCM && chosen.is_none() && ty.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(0) == 16 {
                chosen = Some(ty);
            }
            i += 1;
        }
        let ty = chosen.ok_or_else(|| windows::core::Error::from_hresult(MF_E_INVALIDMEDIATYPE))?;
        t.SetOutputType(0, &ty, 0)?;
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let info = t.GetOutputStreamInfo(0)?;
        Ok(Decoder { t, float, provides: info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0, out_size: info.cbSize.max(16384) })
    }

    /// Decode one AAC frame; interleaved stereo f32 is appended to `out`.
    pub unsafe fn decode(&self, frame: &[u8], out: &mut Vec<f32>) -> Result<()> {
        let mb = MFCreateMemoryBuffer(frame.len() as u32)?;
        let mut p = std::ptr::null_mut();
        mb.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(frame.as_ptr(), p, frame.len());
        mb.Unlock()?;
        mb.SetCurrentLength(frame.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&mb)?;
        if let Err(e) = self.t.ProcessInput(0, &s, 0) {
            if e.code() != MF_E_NOTACCEPTING {
                return Err(e);
            }
        }
        loop {
            let sample = if self.provides {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                Some(s)
            };
            let mut o = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.t.ProcessOutput(0, &mut o, &mut status);
            let s = ManuallyDrop::take(&mut o[0].pSample);
            let _e = ManuallyDrop::take(&mut o[0].pEvents);
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e),
            }
            let Some(s) = s else { continue };
            let mb = s.ConvertToContiguousBuffer()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            mb.Lock(&mut p, None, Some(&mut len))?;
            if self.float {
                out.extend_from_slice(std::slice::from_raw_parts(p as *const f32, len as usize / 4));
            } else {
                out.extend(std::slice::from_raw_parts(p as *const i16, len as usize / 2).iter().map(|&v| v as f32 / 32768.0));
            }
            mb.Unlock()?;
        }
    }
}
