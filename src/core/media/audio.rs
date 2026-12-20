// SPDX-License-Identifier: GPL-3.0-only
//! NPK audio payloads are ordinary RIFF/WAVE or Ogg/Vorbis streams, not IMG data.
//! Decode to interleaved signed PCM16; keep allocation bounded for untrusted archives.

use std::io::Cursor;

const MAX_SAMPLES: usize = 32 * 1024 * 1024; // 64 MiB PCM, independent of compressed size

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    Wav,
    Vorbis,
}

impl AudioFormat {
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
            Some(Self::Wav)
        } else if bytes.starts_with(b"OggS") {
            Some(Self::Vorbis)
        } else {
            None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Wav => "WAV / PCM",
            Self::Vorbis => "Ogg / Vorbis",
        }
    }
}

#[derive(Debug)]
pub struct DecodedAudio {
    pub format: AudioFormat,
    pub channels: u16,
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

impl DecodedAudio {
    pub fn duration_seconds(&self) -> f64 {
        self.samples.len() as f64 / f64::from(self.channels) / f64::from(self.sample_rate)
    }
}

pub fn decode_audio(bytes: &[u8]) -> Result<DecodedAudio, String> {
    decode_audio_while(bytes, || true)
}

pub(crate) fn decode_audio_while(
    bytes: &[u8],
    active: impl Fn() -> bool,
) -> Result<DecodedAudio, String> {
    let checkpoint = || {
        active()
            .then_some(())
            .ok_or_else(|| "音频解码已取消".to_owned())
    };
    checkpoint()?;
    match AudioFormat::detect(bytes).ok_or("不支持的音频文件头（需要 WAV 或 Ogg/Vorbis）")?
    {
        AudioFormat::Wav => decode_wav(bytes, checkpoint),
        AudioFormat::Vorbis => {
            let mut reader = lewton::inside_ogg::OggStreamReader::new(Cursor::new(bytes))
                .map_err(|e| format!("Vorbis 头解析失败: {e}"))?;
            let channels = u16::from(reader.ident_hdr.audio_channels);
            let sample_rate = reader.ident_hdr.audio_sample_rate;
            validate_format(channels, sample_rate)?;
            let mut samples = Vec::new();
            loop {
                checkpoint()?;
                let Some(packet) = reader
                    .read_dec_packet_itl()
                    .map_err(|e| format!("Vorbis 解码失败: {e}"))?
                else {
                    break;
                };
                if u16::from(reader.ident_hdr.audio_channels) != channels
                    || reader.ident_hdr.audio_sample_rate != sample_rate
                {
                    return Err("不支持中途改变声道数或采样率的 Ogg 链接流".into());
                }
                if samples.len().saturating_add(packet.len()) > MAX_SAMPLES {
                    return Err("音频解码超过 64 MiB 预览上限".into());
                }
                samples.extend(packet);
            }
            if samples.is_empty() || samples.len() % usize::from(channels) != 0 {
                return Err("Ogg 音频没有完整采样帧".into());
            }
            Ok(DecodedAudio {
                format: AudioFormat::Vorbis,
                channels,
                sample_rate,
                samples,
            })
        }
    }
}

fn validate_format(channels: u16, sample_rate: u32) -> Result<(), String> {
    if !(1..=2).contains(&channels) || !(8_000..=192_000).contains(&sample_rate) {
        return Err(format!(
            "不支持的音频参数: {channels} 声道 / {sample_rate} Hz"
        ));
    }
    Ok(())
}

fn u16_at(b: &[u8], p: usize) -> u16 {
    u16::from_le_bytes([b[p], b[p + 1]])
}
fn u32_at(b: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
}

fn decode_wav(
    bytes: &[u8],
    checkpoint: impl Fn() -> Result<(), String>,
) -> Result<DecodedAudio, String> {
    let end = (u32_at(bytes, 4) as usize)
        .checked_add(8)
        .ok_or("WAV 长度溢出")?;
    if end > bytes.len() || end < 12 {
        return Err("WAV RIFF 长度无效或被截断".into());
    }
    let mut pos = 12usize;
    let mut fmt = None;
    let mut data = None;
    while pos < end {
        checkpoint()?;
        if end - pos < 8 {
            return Err("WAV chunk 头被截断".into());
        }
        let size = u32_at(bytes, pos + 4) as usize;
        let start = pos + 8;
        let stop = start
            .checked_add(size)
            .filter(|&n| n <= end)
            .ok_or("WAV chunk 超出 RIFF 边界")?;
        match &bytes[pos..pos + 4] {
            b"fmt " => fmt = Some(&bytes[start..stop]),
            b"data" => data = Some(&bytes[start..stop]),
            _ => {} // LIST, JUNK, fact etc. are not audio samples.
        }
        // Some shipped Sound Forge WAVs omit padding after odd-sized data,
        // placing LIST immediately after the last sample. Once fmt + data are
        // bounded, trailing editor metadata is irrelevant to PCM playback.
        if fmt.is_some() && data.is_some() {
            break;
        }
        pos = stop
            .checked_add(size & 1)
            .filter(|&n| n <= end)
            .ok_or("WAV 缺少 chunk 填充字节")?;
    }
    let fmt = fmt
        .filter(|f| f.len() >= 16)
        .ok_or("WAV 缺少有效 fmt chunk")?;
    let data = data.ok_or("WAV 缺少 data chunk")?;
    let tag = u16_at(fmt, 0);
    let channels = u16_at(fmt, 2);
    let sample_rate = u32_at(fmt, 4);
    let bits = u16_at(fmt, 14);
    validate_format(channels, sample_rate)?;
    if !((tag == 1 && matches!(bits, 8 | 16 | 24 | 32)) || (tag == 3 && bits == 32)) {
        return Err(format!(
            "不支持的 WAV 编码: format={tag}, bits={bits}（支持 PCM / Float32）"
        ));
    }
    let width = usize::from(bits / 8);
    let block = usize::from(channels) * width;
    if usize::from(u16_at(fmt, 12)) != block || data.is_empty() || data.len() % block != 0 {
        return Err("WAV 采样帧长度或 blockAlign 无效".into());
    }
    if data.len() / width > MAX_SAMPLES {
        return Err("音频解码超过 64 MiB 预览上限".into());
    }
    checkpoint()?;
    let mut samples = Vec::with_capacity(data.len() / width);
    for chunk in data.chunks(width * 16_384) {
        checkpoint()?;
        samples.extend(chunk.chunks_exact(width).map(|s| match (tag, bits) {
            (1, 8) => (i16::from(s[0]) - 128) << 8,
            (1, 16) => i16::from_le_bytes([s[0], s[1]]),
            (1, 24) => i16::from_le_bytes([s[1], s[2]]),
            (1, 32) => i16::from_le_bytes([s[2], s[3]]),
            (3, 32) => {
                (f32::from_le_bytes(s.try_into().unwrap()).clamp(-1.0, 1.0) * 32767.0) as i16
            }
            _ => unreachable!(),
        }));
    }
    Ok(DecodedAudio {
        format: AudioFormat::Wav,
        channels,
        sample_rate,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn wav_can_cancel_between_sample_blocks_without_returning_partial_pcm() {
        let size = 16_384u32 + 2;
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(size + 36).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(b"\x01\0\x08\0data");
        wav.extend_from_slice(&size.to_le_bytes());
        wav.resize(wav.len() + size as usize, 128);
        assert_eq!(decode_audio(&wav).unwrap().samples, vec![0; size as usize]);
        let calls = Cell::new(0);
        let decoded = decode_audio_while(&wav, || {
            calls.set(calls.get() + 1);
            // Entry, fmt, data, allocation, first block, then cancel the second.
            calls.get() < 6
        });
        assert_eq!(calls.get(), 6);
        assert!(decoded.unwrap_err().contains("取消"));
    }
}
