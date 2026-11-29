pub mod capture;
pub mod clock;
pub mod engine;
pub mod meter;
pub mod monitor;
pub mod obs_link;
pub mod osc;
pub mod queue;
pub mod ring;
#[cfg(windows)]
pub mod wasapi;
#[cfg(windows)]
mod windows_dnssd;

#[cfg(windows)]
mod vrchat_audio;

#[cfg(windows)]
pub mod game_audio;

#[cfg(all(target_os = "linux", feature = "linux-native"))]
#[path = "linux_game_audio.rs"]
pub mod game_audio;
#[cfg(all(target_os = "linux", feature = "linux-native"))]
pub mod pipewire;

pub mod playback;
