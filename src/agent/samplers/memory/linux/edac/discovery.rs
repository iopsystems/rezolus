// Finds the EDAC memory controllers registered with the kernel.
//
// The EDAC core creates `/sys/devices/system/edac/mc/mcN` when a driver
// registers controller N (`edac_mc_add_mc`) and removes it when the driver
// unregisters it. `ras:mc_event` only fires for a registered controller, but
// the tracepoint itself exists whether or not one is: it is defined in
// `drivers/ras/ras.c`, built in whenever `CONFIG_RAS` is set, and the EDAC
// core (`edac_core`) and its drivers are separate and usually modules. So a
// host with the tracepoint and no `mcN` has no EDAC driver bound, and the
// sampler reports itself unsupported there rather than a count of zero.
//
// Platform-neutral so its tests run everywhere: it reads files under a
// directory it is given.

use std::path::Path;

/// Where the EDAC core lists memory controllers.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const EDAC_MC: &str = "/sys/devices/system/edac/mc";

/// A registered memory controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controller {
    /// N in `mcN`: the controller's `mc_idx`, the tracepoint's `mc_index`.
    pub index: usize,
    /// `mcN/mc_name`, the driver's name for the controller (for example
    /// `Skylake Socket#0 IMC#0`), when it can be read.
    pub name: Option<String>,
}

/// The controllers under `root` (normally [`EDAC_MC`]), by index. Empty when
/// `root` is missing or unreadable.
pub fn controllers(root: &Path) -> Vec<Controller> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };

    let mut found: Vec<Controller> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file_name = entry.file_name();
            let index = file_name.to_str()?.strip_prefix("mc")?.parse().ok()?;
            // sysfs entries are directories (followed through symlinks).
            if !entry.path().is_dir() {
                return None;
            }
            let name = std::fs::read_to_string(entry.path().join("mc_name"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Some(Controller { index, name })
        })
        .collect();

    found.sort_by_key(|c| c.index);
    found
}

/// Why the sampler cannot count anything yet, or `None` when a controller is
/// registered under `root`.
pub fn waiting_reason(root: &Path) -> Option<String> {
    if !controllers(root).is_empty() {
        return None;
    }

    Some(format!(
        "no EDAC memory controller registered ({} has no mcN): no EDAC driver is bound; \
         starts when one registers",
        root.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mc(root: &Path, index: usize, name: Option<&str>) {
        let dir = root.join(format!("mc{index}"));
        std::fs::create_dir_all(&dir).unwrap();
        // Every controller directory has the counters, which this sampler
        // does not read.
        std::fs::write(dir.join("ce_count"), "0\n").unwrap();
        std::fs::write(dir.join("ue_count"), "0\n").unwrap();
        if let Some(name) = name {
            std::fs::write(dir.join("mc_name"), format!("{name}\n")).unwrap();
        }
    }

    /// No EDAC core loaded: `/sys/devices/system/edac` does not exist.
    #[test]
    fn no_edac_directory_is_no_controller_and_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sys/devices/system/edac/mc");
        assert!(controllers(&root).is_empty());
        let reason = waiting_reason(&root).expect("unsupported");
        assert!(reason.contains("no EDAC driver is bound"), "{reason}");
    }

    /// EDAC core loaded, no driver bound: the `mc` directory exists, with
    /// only the core's own attributes in it (a VM, typically).
    #[test]
    fn an_empty_mc_directory_is_no_controller_and_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("mc");
        std::fs::create_dir_all(root.join("power")).unwrap();
        std::fs::write(root.join("uevent"), "").unwrap();
        assert!(controllers(&root).is_empty());
        assert!(waiting_reason(&root).is_some());
    }

    #[test]
    fn controllers_are_found_by_index_with_their_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        mc(root, 10, Some("Skylake Socket#1 IMC#0"));
        mc(root, 0, Some("Skylake Socket#0 IMC#0"));
        mc(root, 1, None);
        // Not controllers: a file named like one, and other entries.
        std::fs::write(root.join("mc2"), "").unwrap();
        std::fs::create_dir_all(root.join("mcx")).unwrap();
        std::fs::create_dir_all(root.join("power")).unwrap();

        assert_eq!(
            controllers(root),
            vec![
                Controller {
                    index: 0,
                    name: Some("Skylake Socket#0 IMC#0".to_string())
                },
                Controller {
                    index: 1,
                    name: None
                },
                Controller {
                    index: 10,
                    name: Some("Skylake Socket#1 IMC#0".to_string())
                },
            ]
        );
        assert_eq!(waiting_reason(root), None);
    }

    #[test]
    fn an_empty_mc_name_is_no_name() {
        let dir = tempfile::tempdir().unwrap();
        mc(dir.path(), 0, Some(""));
        assert_eq!(controllers(dir.path())[0].name, None);
    }
}
