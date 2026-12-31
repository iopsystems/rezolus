#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

// The NVIDIA video-engine mapping is plain Rust with its own tests; build
// them where the Linux sampler is not, so they run on every platform's CI.
#[cfg(all(test, not(target_os = "linux")))]
#[path = "linux/nvidia/video.rs"]
#[allow(dead_code)]
mod nvidia_video;
