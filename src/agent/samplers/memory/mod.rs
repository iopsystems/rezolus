#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(not(target_os = "linux"))]
mod stats {
    mod cgroup {
        include!("./linux/cgroup/stats.rs");
    }

    mod edac {
        include!("./linux/edac/stats.rs");
    }

    #[cfg(not(target_os = "macos"))]
    mod meminfo {
        include!("./linux/meminfo/stats.rs");
    }

    mod pagecache {
        include!("./linux/pagecache/stats.rs");
    }

    mod slabinfo {
        include!("./linux/slabinfo/stats.rs");
    }

    #[cfg(not(target_os = "macos"))]
    mod vmstat {
        include!("./linux/vmstat/stats.rs");
    }

    mod writeback {
        include!("./linux/writeback/stats.rs");
    }
}

// The EDAC controller discovery is platform-neutral; compiled here only so its
// tests run on every platform.
#[cfg(all(test, not(target_os = "linux")))]
mod edac_discovery {
    include!("./linux/edac/discovery.rs");
}
