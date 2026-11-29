//! One playback clock for video, microphone and game audio. Capture and delayed
//! monitoring never use this clock or these queues.
use anyhow::{Result, ensure};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use vsm_video::{
    VideoFrame,
    decode::{DecodedFrame, Decoder},
};

#[derive(Clone, Debug)]
pub enum PlaybackCommand {
    Load {
        path: PathBuf,
        game_audio: Option<PathBuf>,
        video: bool,
    },
    Play(bool),
    Seek(f64),
    Mix {
        microphone: bool,
        game: bool,
        volume: f32,
    },
    Clear,
}
#[derive(Clone, Debug, Default)]
pub struct PlaybackSnapshot {
    pub loaded: bool,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    pub has_game_audio: bool,
    pub video: bool,
    pub error: String,
    pub source: Option<PathBuf>,
    pub peaks: [f32; 2],
}
struct Block {
    start: i64,
    samples: Vec<f32>,
}
struct Mix {
    status: PlaybackSnapshot,
    position: i64,
    microphone: bool,
    game: bool,
    volume: f32,
    audio: [VecDeque<Block>; 2],
}
impl Default for Mix {
    fn default() -> Self {
        Self {
            status: Default::default(),
            position: 0,
            microphone: true,
            game: true,
            volume: 1.,
            audio: [VecDeque::new(), VecDeque::new()],
        }
    }
}
impl Mix {
    fn reset(&mut self) {
        let volume = self.volume;
        *self = Self::default();
        self.volume = volume;
    }
    fn sample(queue: &mut VecDeque<Block>, position: i64, channel: usize) -> f32 {
        while queue
            .front()
            .is_some_and(|b| b.start + b.samples.len() as i64 / 2 <= position)
        {
            queue.pop_front();
        }
        queue
            .front()
            .and_then(|b| {
                let offset = position - b.start;
                (offset >= 0)
                    .then(|| b.samples.get(offset as usize * 2 + channel).copied())
                    .flatten()
            })
            .unwrap_or(0.)
    }
    fn render(&mut self, output: &mut [f32]) {
        output.fill(0.);
        self.status.peaks = [0.; 2];
        if !self.status.playing {
            return;
        }
        let end = (self.status.duration * 48000.).round() as i64;
        for frame in output.chunks_exact_mut(2) {
            if self.position >= end {
                self.status.playing = false;
                break;
            }
            for (channel, sample) in frame.iter_mut().enumerate() {
                let mic = Self::sample(&mut self.audio[0], self.position, channel);
                let game = Self::sample(&mut self.audio[1], self.position, channel);
                *sample = ((if self.microphone { mic } else { 0. })
                    + (if self.game { game } else { 0. }))
                    * self.volume;
                *sample = sample.clamp(-1., 1.);
                self.status.peaks[channel] = self.status.peaks[channel].max(sample.abs());
            }
            self.position += 1;
        }
        self.status.position = self.position as f64 / 48000.;
    }
}
struct Source {
    decoder: Decoder,
    eof: bool,
}
impl Source {
    fn fill(&mut self, mix: &Arc<Mutex<Mix>>, track: usize) -> Result<()> {
        for _ in 0..32 {
            let needed = {
                let s = mix.lock().unwrap();
                s.audio[track]
                    .back()
                    .is_none_or(|b| b.start + ((b.samples.len() / 2) as i64) < s.position + 24000)
            };
            if self.eof || !needed {
                break;
            }
            match self.decoder.next_frame()? {
                Some(DecodedFrame::Audio { seconds, samples }) => {
                    ensure!(seconds.is_finite(), "Invalid decoded audio clock");
                    mix.lock().unwrap().audio[track].push_back(Block {
                        start: (seconds * 48000.).round() as i64,
                        samples,
                    });
                }
                None => self.eof = true,
                _ => anyhow::bail!("Audio decoder returned video"),
            }
        }
        Ok(())
    }
    fn seek(&mut self, seconds: f64) -> Result<()> {
        self.decoder.seek(seconds)?;
        self.eof = false;
        Ok(())
    }
}

enum Request {
    Command(PlaybackCommand),
    Clear(mpsc::Sender<()>),
    Stop,
}
pub struct Playback {
    send: mpsc::SyncSender<Request>,
    mix: Arc<Mutex<Mix>>,
    frame: Arc<Mutex<Option<VideoFrame>>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Playback {
    pub fn new() -> Result<Self> {
        let (send, receive) = mpsc::sync_channel(32);
        let mix = Arc::new(Mutex::new(Mix::default()));
        let frame = Arc::new(Mutex::new(None));
        let (state, picture) = (mix.clone(), frame.clone());
        let worker = thread::Builder::new()
            .name("vsm-player".into())
            .spawn(move || {
                let mut audio: [Option<Source>; 2] = [None, None];
                let mut video: Option<Decoder> = None;
                let mut next_video: Option<DecodedFrame> = None;
                let mut output: Option<vsm_live::playback::PlaybackOutput> = None;
                loop {
                    let request = receive.recv_timeout(Duration::from_millis(10));
                    if matches!(
                        request,
                        Ok(Request::Stop) | Err(mpsc::RecvTimeoutError::Disconnected)
                    ) {
                        break;
                    }
                    if let Ok(Request::Clear(reply)) = request {
                        state.lock().unwrap().reset();
                        audio = [None, None];
                        video = None;
                        next_video = None;
                        *picture.lock().unwrap() = None;
                        let _ = reply.send(());
                        continue;
                    }
                    let result = (|| -> Result<()> {
                        if let Ok(Request::Command(command)) = request {
                            match command {
                                PlaybackCommand::Clear => {
                                    state.lock().unwrap().reset();
                                    audio = [None, None];
                                    video = None;
                                    next_video = None;
                                    *picture.lock().unwrap() = None;
                                }
                                PlaybackCommand::Load {
                                    path,
                                    game_audio,
                                    video: with_video,
                                } => {
                                    state.lock().unwrap().reset();
                                    audio = [None, None];
                                    video = None;
                                    next_video = None;
                                    *picture.lock().unwrap() = None;
                                    state.lock().unwrap().status.source = Some(path.clone());
                                    let main = Decoder::open(&path, true)?;
                                    let mut duration = main.duration();
                                    audio[0] = Some(Source {
                                        decoder: main,
                                        eof: false,
                                    });
                                    if with_video {
                                        video = Some(Decoder::open(&path, false)?);
                                        duration = duration.max(video.as_ref().unwrap().duration());
                                    }
                                    if let Some(path) = game_audio {
                                        audio[1] = Some(Source {
                                            decoder: Decoder::open(&path, true)?,
                                            eof: false,
                                        });
                                    }
                                    let mut s = state.lock().unwrap();
                                    s.status = PlaybackSnapshot {
                                        loaded: true,
                                        duration,
                                        has_game_audio: audio[1].is_some(),
                                        video: with_video,
                                        source: Some(path),
                                        ..Default::default()
                                    };
                                }
                                PlaybackCommand::Play(playing) => {
                                    if playing {
                                        ensure!(
                                            state.lock().unwrap().status.loaded,
                                            "先に録音を選んでください"
                                        );
                                        let rewind = {
                                            let s = state.lock().unwrap();
                                            s.status.position >= s.status.duration
                                        };
                                        if rewind {
                                            for source in audio.iter_mut().flatten() {
                                                source.seek(0.)?;
                                            }
                                            if let Some(video) = video.as_mut() {
                                                video.seek(0.)?;
                                            }
                                            next_video = None;
                                            *picture.lock().unwrap() = None;
                                            let mut s = state.lock().unwrap();
                                            s.position = 0;
                                            s.status.position = 0.;
                                            s.audio.iter_mut().for_each(VecDeque::clear);
                                        }
                                        for (track, source) in audio.iter_mut().enumerate() {
                                            if let Some(source) = source {
                                                source.fill(&state, track)?;
                                            }
                                        }
                                        if output.as_ref().is_none_or(
                                            vsm_live::playback::PlaybackOutput::finished,
                                        ) {
                                            output.take();
                                            let render = state.clone();
                                            let failed = state.clone();
                                            output =
                                                Some(vsm_live::playback::PlaybackOutput::start(
                                                    move |samples| {
                                                        render.lock().unwrap().render(samples)
                                                    },
                                                    move |error| {
                                                        let mut s = failed.lock().unwrap();
                                                        s.status.error = error;
                                                        s.status.playing = false;
                                                    },
                                                )?);
                                        }
                                    }
                                    let mut s = state.lock().unwrap();
                                    s.status.error.clear();
                                    s.status.playing = playing;
                                }
                                PlaybackCommand::Seek(seconds) => {
                                    let duration = state.lock().unwrap().status.duration;
                                    ensure!(
                                        seconds.is_finite() && seconds >= 0.,
                                        "Invalid media position"
                                    );
                                    let seconds = seconds.min(duration);
                                    let playing = {
                                        let mut s = state.lock().unwrap();
                                        let p = s.status.playing;
                                        s.status.playing = false;
                                        s.audio.iter_mut().for_each(VecDeque::clear);
                                        p
                                    };
                                    for source in audio.iter_mut().flatten() {
                                        source.seek(seconds)?;
                                    }
                                    if let Some(video) = video.as_mut() {
                                        video.seek(seconds)?;
                                    }
                                    next_video = None;
                                    *picture.lock().unwrap() = None;
                                    let mut s = state.lock().unwrap();
                                    s.position = (seconds * 48000.).round() as i64;
                                    s.status.position = seconds;
                                    s.status.playing = playing;
                                }
                                PlaybackCommand::Mix {
                                    microphone,
                                    game,
                                    volume,
                                } => {
                                    ensure!(volume.is_finite(), "Invalid playback volume");
                                    let mut s = state.lock().unwrap();
                                    s.microphone = microphone;
                                    s.game = game;
                                    s.volume = volume.clamp(0., 1.);
                                }
                            }
                        }
                        for (track, source) in audio.iter_mut().enumerate() {
                            if let Some(source) = source {
                                source.fill(&state, track)?;
                            }
                        }
                        if let Some(decoder) = video.as_mut() {
                            let at = state.lock().unwrap().status.position;
                            let mut latest = None;
                            let mut ended = false;
                            for _ in 0..32 {
                                if next_video.is_none() {
                                    next_video = decoder.next_frame()?;
                                }
                                match next_video.take() {
                                    Some(DecodedFrame::Video { seconds, frame })
                                        if seconds <= at + 0.001 =>
                                    {
                                        latest = Some((seconds, frame));
                                    }
                                    Some(frame) => {
                                        next_video = Some(frame);
                                        break;
                                    }
                                    None => {
                                        ended = true;
                                        break;
                                    }
                                }
                            }
                            if let Some((seconds, frame)) = latest
                                && (ended || next_video.is_some() || at - seconds < 0.08)
                            {
                                *picture.lock().unwrap() = Some(frame);
                            }
                        }
                        Ok(())
                    })();
                    if let Err(error) = result {
                        let mut s = state.lock().unwrap();
                        s.status.playing = false;
                        s.status.error = format!("{error:#}");
                    }
                }
                drop(output);
            })?;
        Ok(Self {
            send,
            mix,
            frame,
            worker: Some(worker),
        })
    }
    pub fn command(&self, command: PlaybackCommand) -> Result<()> {
        self.send
            .try_send(Request::Command(command))
            .map_err(|e| anyhow::anyhow!("再生操作を受け付けられません：{e}"))
    }
    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.mix.lock().unwrap().status.clone()
    }
    pub fn frame(&self) -> Option<VideoFrame> {
        self.frame.lock().unwrap().clone()
    }
    /// Acknowledge after decoder/file handles have been released. Hosts can
    /// rename a take on Windows without blocking their UI thread.
    pub fn release_media(&self) -> Result<mpsc::Receiver<()>> {
        let (send, receive) = mpsc::channel();
        self.send
            .try_send(Request::Clear(send))
            .map_err(|error| anyhow::anyhow!("再生終了を受け付けられません：{error}"))?;
        Ok(receive)
    }
}
impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.send.send(Request::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_tracks_share_one_clock_and_pause_and_seek_drop_old_samples() {
        let mut mix = Mix::default();
        mix.status.duration = 2.;
        mix.status.playing = true;
        mix.audio[0].push_back(Block {
            start: 0,
            samples: vec![0.2; 8],
        });
        mix.audio[1].push_back(Block {
            start: 1,
            samples: vec![0.3; 8],
        });
        let mut out = [0.; 4];
        mix.render(&mut out);
        assert_eq!(out, [0.2, 0.2, 0.5, 0.5]);
        assert_eq!(mix.status.peaks, [0.5, 0.5]);
        mix.microphone = false;
        mix.render(&mut out);
        assert_eq!(out, [0.3; 4]);
        let position = mix.position;
        mix.status.playing = false;
        mix.render(&mut out);
        assert_eq!(out, [0.; 4]);
        assert_eq!(mix.status.peaks, [0., 0.]);
        assert_eq!(mix.position, position);
        mix.audio.iter_mut().for_each(VecDeque::clear);
        mix.position = 48000;
        mix.status.playing = true;
        mix.render(&mut out);
        assert_eq!(out, [0.; 4]);
    }
    #[cfg(any(windows, all(target_os = "linux", feature = "linux-native")))]
    #[test]
    fn releasing_media_closes_decoder_handles_and_preserves_mute() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vsm-player-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir_all(&root)?;
        let path = root.join("音声.wav");
        let mut wave = vsm_core::wave::header(&vsm_core::wave::float_format(2), 8, 4800)?;
        for _ in 0..9600 {
            wave.extend(0.25_f32.to_le_bytes());
        }
        std::fs::write(&path, wave)?;
        let player = Playback::new()?;
        player.command(PlaybackCommand::Mix {
            microphone: true,
            game: true,
            volume: 0.,
        })?;
        player.command(PlaybackCommand::Load {
            path: path.clone(),
            game_audio: None,
            video: false,
        })?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !player.snapshot().loaded
            && player.snapshot().error.is_empty()
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        ensure!(
            player.snapshot().loaded,
            "Load: {}",
            player.snapshot().error
        );
        player
            .release_media()?
            .recv_timeout(Duration::from_secs(5))?;
        assert!(!player.snapshot().loaded);
        assert!(player.snapshot().source.is_none());
        assert_eq!(player.mix.lock().unwrap().volume, 0.);
        std::fs::rename(path, root.join("renamed.wav"))?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
