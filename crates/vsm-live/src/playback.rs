//! Immediate playback output, separate from the capture monitor's 300 ms clock.
use anyhow::Result;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};

pub struct PlaybackOutput {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl PlaybackOutput {
    pub fn finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn start(
        mut render: impl FnMut(&mut [f32]) + Send + 'static,
        failed: impl Fn(String) + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let worker = thread::Builder::new()
            .name("vsm-playback-output".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    #[cfg(windows)]
                    {
                        let output = crate::wasapi::Output::open_default()?;
                        while !cancel.load(Ordering::Relaxed) {
                            if let Some((count, _)) = output.wait()? {
                                let mut samples = vec![0.; count as usize * 2];
                                render(&mut samples);
                                output.write(&samples)?;
                            }
                        }
                        Ok(())
                    }
                    #[cfg(all(target_os = "linux", feature = "linux-native"))]
                    {
                        crate::pipewire::play(
                            crate::pipewire::Output::Library,
                            &cancel,
                            |samples, _| render(samples),
                        )
                    }
                    #[cfg(not(any(windows, all(target_os = "linux", feature = "linux-native"))))]
                    {
                        let _ = (&cancel, &mut render);
                        anyhow::bail!("Native playback output is unavailable")
                    }
                })();
                if let Err(error) = result {
                    failed(format!("{error:#}"));
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}
impl Drop for PlaybackOutput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
