//! File playback decoding; independent from camera capture and recording.
use anyhow::Result;
use std::{path::Path, sync::Arc};

#[derive(Clone, Debug)]
pub enum DecodedFrame {
    Audio {
        seconds: f64,
        samples: Vec<f32>,
    },
    Video {
        seconds: f64,
        frame: crate::VideoFrame,
    },
}
#[cfg(all(target_os = "linux", feature = "linux-native"))]
#[path = "decode_linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "decode_windows.rs"]
mod platform;
#[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
pub use platform::Decoder;

#[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
pub struct Decoder;
#[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
impl Decoder {
    pub fn open(_path: &Path, _audio: bool) -> Result<Self> {
        anyhow::bail!("Native media decoding is unavailable")
    }
    pub fn duration(&self) -> f64 {
        0.
    }
    pub fn seek(&mut self, _seconds: f64) -> Result<()> {
        anyhow::bail!("Native media decoding is unavailable")
    }
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame>> {
        Ok(None)
    }
}

pub(super) fn video(seconds: f64, width: u32, height: u32, bgra: Vec<u8>) -> DecodedFrame {
    DecodedFrame::Video {
        seconds,
        frame: crate::VideoFrame {
            width,
            height,
            qpc_ns: (seconds * 1e9) as i64,
            bgra: Arc::new(bgra),
        },
    }
}

#[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
pub(super) fn mix_recorded_audio(
    microphone: &Path,
    game: &Path,
    frames: u64,
    mut write: impl FnMut(&[f32]) -> Result<()>,
) -> Result<()> {
    use anyhow::{Context, ensure};

    struct Block {
        start: i64,
        samples: Vec<f32>,
    }
    impl Block {
        fn end(&self) -> i64 {
            self.start.saturating_add(self.samples.len() as i64 / 2)
        }
    }
    struct Track {
        decoder: Decoder,
        block: Option<Block>,
        ended: bool,
    }
    impl Track {
        fn open(path: &Path) -> Result<Self> {
            Ok(Self {
                decoder: Decoder::open(path, true)?,
                block: None,
                ended: false,
            })
        }
        fn add_to(&mut self, start: i64, output: &mut [f32]) -> Result<()> {
            let end = start + output.len() as i64 / 2;
            let mut at = start;
            while at < end && !self.ended {
                let Some(block) = self.block.as_ref().filter(|block| block.end() > at) else {
                    match self.decoder.next_frame()? {
                        Some(DecodedFrame::Audio { seconds, samples }) => {
                            ensure!(seconds.is_finite(), "Invalid decoded audio timestamp");
                            self.block = Some(Block {
                                start: (seconds * 48000.).round() as i64,
                                samples,
                            });
                        }
                        None => self.ended = true,
                        _ => anyhow::bail!("Audio decoder returned video"),
                    }
                    continue;
                };
                let first = at.max(block.start);
                let last = end.min(block.end());
                if first >= last {
                    break;
                }
                let source = (first - block.start) as usize * 2;
                let target = (first - start) as usize * 2;
                let count = (last - first) as usize * 2;
                for (mixed, sample) in output[target..target + count]
                    .iter_mut()
                    .zip(&block.samples[source..source + count])
                {
                    if sample.is_finite() {
                        // Two full-scale inputs can sum without clipping.
                        *mixed += sample.clamp(-1., 1.) * 0.5;
                    }
                }
                at = last;
            }
            Ok(())
        }
    }

    let frames = i64::try_from(frames)?;
    let mut microphone = Track::open(microphone).context("Cannot decode the microphone track")?;
    let mut game = Track::open(game).context("Cannot decode the VRChat audio track")?;
    let mut buffer = [0.; 4096 * 2];
    // Both finalized tracks use the video's timeline, including the applied
    // microphone offset. Timestamped overlap handles AAC priming and padding.
    for first in (0..frames).step_by(buffer.len() / 2) {
        let output = &mut buffer[..((frames - first).min(4096) as usize * 2)];
        output.fill(0.);
        microphone.add_to(first, output)?;
        game.add_to(first, output)?;
        write(output)?;
    }
    Ok(())
}

#[cfg(all(test, any(windows, all(target_os = "linux", feature = "linux-native"))))]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn native_decoder_streams_wav_seeks_and_releases_its_file() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vsm-decode-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir_all(&root)?;
        let path = root.join("音声.wav");
        let frames = 96000_u32;
        let bytes = frames * 4;
        let mut file = std::fs::File::create(&path)?;
        file.write_all(b"RIFF")?;
        file.write_all(&(36 + bytes).to_le_bytes())?;
        file.write_all(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00")?;
        file.write_all(&48000_u32.to_le_bytes())?;
        file.write_all(&192000_u32.to_le_bytes())?;
        file.write_all(b"\x04\x00\x10\x00data")?;
        file.write_all(&bytes.to_le_bytes())?;
        for index in 0..frames {
            let sample =
                ((f64::from(index) * std::f64::consts::TAU * 440. / 48000.).sin() * 10000.) as i16;
            file.write_all(&sample.to_le_bytes())?;
            file.write_all(&sample.to_le_bytes())?;
        }
        drop(file);
        // The library opens the resolved session path.
        let path = path.canonicalize()?;
        let mut decoder = Decoder::open(&path, true)?;
        assert!((decoder.duration() - 2.).abs() < 0.01);
        let Some(DecodedFrame::Audio { seconds, samples }) = decoder.next_frame()? else {
            panic!("PCM audio expected");
        };
        assert!(seconds.abs() < 0.05);
        assert!(!samples.is_empty() && samples.len() % 2 == 0);
        assert!(samples.iter().all(|sample| sample.is_finite()));
        assert!(samples.iter().any(|sample| sample.abs() > 0.1));
        decoder.seek(1.25)?;
        let Some(DecodedFrame::Audio { seconds, .. }) = decoder.next_frame()? else {
            panic!("PCM audio after seek expected");
        };
        assert!((1.0..=1.3).contains(&seconds), "seek time {seconds}");
        drop(decoder);
        std::fs::rename(path, root.join("renamed.wav"))?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
