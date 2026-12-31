#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

// The drop reasons `network_interfaces` counts, platform independent so its
// tests run on every platform; on Linux it is a module of the sampler.
#[cfg(all(test, not(target_os = "linux")))]
#[path = "linux/interfaces/reasons.rs"]
#[allow(dead_code)]
mod interfaces_reasons;

#[cfg(not(target_os = "linux"))]
mod stats {
    mod ethtool {
        include!("./linux/ethtool/stats.rs");
    }

    mod interfaces {
        include!("./linux/interfaces/stats.rs");
    }

    #[cfg(not(target_os = "macos"))]
    mod traffic {
        include!("./linux/traffic/stats.rs");
    }
}
