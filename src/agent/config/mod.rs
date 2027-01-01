use crate::debug;

use serde::Deserialize;

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;

mod external_metrics;
mod general;
mod log;
mod sampler;
mod scheduler;

use external_metrics::ExternalMetrics;
use general::General;
pub use general::SnapshotFormat;
use log::Log;
use sampler::Sampler as SamplerConfig;
use scheduler::Scheduler;

fn enabled() -> bool {
    true
}

/// Samplers that are never enabled by the `[defaults]` fallback — they must be
/// explicitly opted into with `enabled = true` in their own `[samplers.<name>]`
/// section. Reserved for samplers whose cost makes accidental activation
/// (e.g. via an absent/commented config) unacceptable.
const OPT_IN_SAMPLERS: &[&str] = &[
    "ext4_ops",
    "gpu_amd_pmu",
    "memory_cgroup",
    "memory_pagecache",
    "xfs_log",
];

/// Parts of samplers that were not merged from older ones: a source the
/// sampler can leave out. Each is on by default unless `OPT_IN_PARTS` lists it.
const SAMPLER_PARTS: &[(&str, &[&str])] =
    &[("hw_sensors", &["corsair_axi"]), ("syscall", &["errors"])];

/// Parts that are off unless the sampler's section turns them on, as
/// (sampler, part). `syscall`'s `errors` adds work to every syscall exit, and
/// more to a failed one: 9 ns per syscall on average in one measurement where
/// 3 in 8 calls failed (docs/metrics.md, "Failed syscalls").
const OPT_IN_PARTS: &[(&str, &str)] = &[("syscall", "errors")];

/// An old sampler, the part of the merged sampler it became, and whether it
/// had a per-cgroup path (so its `cgroup_attribution` carries over).
type MergedPart = (&'static str, &'static str, bool);

/// Samplers that were merged into one, so that each kernel hook carries one
/// Rezolus program (docs/journal/2026-10-03-one-program-per-hook.md): the new
/// sampler and its old ones.
const MERGED_SAMPLERS: &[(&str, &[MergedPart])] = &[
    (
        "syscall",
        &[
            ("syscall_counts", "counts", true),
            ("syscall_latency", "latency", false),
        ],
    ),
    (
        "blockio",
        &[
            ("blockio_requests", "requests", false),
            ("blockio_latency", "latency", false),
        ],
    ),
    (
        "scheduler",
        &[
            ("scheduler_runqueue", "runqueue", true),
            ("cpu_migrations", "migrations", true),
        ],
    ),
];

fn listen() -> String {
    "0.0.0.0:4241".into()
}

fn ttl() -> String {
    "10ms".into()
}

/// Remove an empty `[samplers.<merged>]` table when the config also has a
/// section of one of its old samplers.
///
/// An empty section sets nothing, but [`Config::translate_merged_samplers`]
/// ignores the old sections whenever the merged one is present. The reference
/// `config/agent.toml` has empty `[samplers.blockio]`, `[samplers.scheduler]`
/// and `[samplers.syscall]` sections, so with it as the main file an old
/// section in a drop-in would otherwise be ignored.
fn drop_empty_merged_sections(table: &mut toml::Table) {
    let Some(toml::Value::Table(samplers)) = table.get_mut("samplers") else {
        return;
    };
    for (merged, parts) in MERGED_SAMPLERS {
        let has_old = parts.iter().any(|(old, _, _)| samplers.contains_key(*old));
        let empty = matches!(samplers.get(*merged), Some(toml::Value::Table(t)) if t.is_empty());
        if has_old && empty {
            samplers.remove(*merged);
        }
    }
}

#[derive(Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    general: General,
    #[serde(default)]
    scheduler: Scheduler,
    #[serde(default)]
    log: Log,
    #[serde(default)]
    external_metrics: ExternalMetrics,
    #[serde(default)]
    defaults: SamplerConfig,
    #[serde(default)]
    samplers: HashMap<String, SamplerConfig>,
    /// The files `load` read, in the order they were applied.
    #[serde(skip)]
    files: Vec<std::path::PathBuf>,
}

impl Config {
    /// Read `path` and the drop-ins in its `<stem>.d/` directory
    /// ([`crate::common::config_files`]), then check the merged result.
    pub fn load(path: &dyn AsRef<Path>) -> Result<Self, String> {
        let (mut table, files) = crate::common::config_files::load_table(path.as_ref())?;
        drop_empty_merged_sections(&mut table);
        let mut config: Config = crate::common::config_files::deserialize(table, &files)?;
        config.files = files;

        for warning in config.translate_merged_samplers() {
            eprintln!("config: {warning}");
        }
        for warning in config.unknown_names() {
            eprintln!("config: {warning}");
        }

        config.general.check();
        config.scheduler.check();
        config.external_metrics.check();

        config.defaults.check("default");

        for (name, config) in config.samplers.iter() {
            config.check(name);
        }

        Ok(config)
    }

    /// Rewrite the sections of samplers that were merged into one as the
    /// merged sampler's section, so an old config keeps its meaning, and
    /// return a warning for each section rewritten or ignored.
    ///
    /// Each part's switch is the old sampler's resolved `enabled` (its own
    /// section, else `[defaults]`, else on), so an old section that is absent
    /// neither adds nor drops a part. The merged sampler is enabled when any
    /// part is. The `cgroup_attribution` of an old sampler that had a
    /// per-cgroup path becomes the merged section's; on one that had none it
    /// did nothing, and is reported and dropped. A non-empty section for the
    /// merged sampler wins over old ones, which are then reported as ignored;
    /// `load` removes an empty one first (`drop_empty_merged_sections`).
    fn translate_merged_samplers(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();
        for (merged, parts) in MERGED_SAMPLERS {
            if !parts
                .iter()
                .any(|(old, _, _)| self.samplers.contains_key(*old))
            {
                continue;
            }
            if self.samplers.contains_key(*merged) {
                for (old, _, _) in parts.iter() {
                    if self.samplers.remove(*old).is_some() {
                        warnings.push(format!(
                            "[samplers.{old}] is ignored: the sampler is now part of \
                             [samplers.{merged}], which this config also sets"
                        ));
                    }
                }
                continue;
            }
            let default_on = self.defaults.enabled().unwrap_or(enabled());
            // Every sampler merged so far defaulted `cgroup_attribution` on.
            let default_attribution = self.defaults.cgroup_attribution().unwrap_or(true);
            let mut section = SamplerConfig::default();
            let mut any_on = false;
            let mut any_explicit = false;
            // Each enabled part's effective `cgroup_attribution` as its old
            // sampler resolved it: its own section, else [defaults], else on.
            let mut attributions: Vec<(&str, bool)> = Vec::new();
            for (old, part, attributes) in parts.iter() {
                let old_section = self.samplers.remove(*old);
                let on = old_section
                    .as_ref()
                    .and_then(|s| s.enabled())
                    .unwrap_or(default_on);
                section.set_part(part, on);
                any_on |= on;
                let explicit = old_section.as_ref().and_then(|s| s.cgroup_attribution());
                if *attributes {
                    any_explicit |= explicit.is_some();
                    if on {
                        attributions.push((old, explicit.unwrap_or(default_attribution)));
                    }
                } else if explicit.is_some() {
                    warnings.push(format!(
                        "[samplers.{old}] cgroup_attribution is ignored: {old} had no \
                         per-cgroup series"
                    ));
                }
                if old_section.is_some() {
                    warnings.push(format!(
                        "[samplers.{old}] is deprecated: the sampler is now part `{part}` of \
                         [samplers.{merged}] (read as {part} = {on})"
                    ));
                }
            }
            // The merged sampler has one `cgroup_attribution` for every part.
            // If the parts' old samplers disagreed, it is on, so no series
            // that was exported disappears, and the difference is reported.
            if any_explicit {
                let attribution = attributions.iter().any(|(_, on)| *on);
                if attributions.iter().any(|(_, on)| *on != attribution) {
                    let list: Vec<String> = attributions
                        .iter()
                        .map(|(old, on)| format!("{old} {}", if *on { "on" } else { "off" }))
                        .collect();
                    warnings.push(format!(
                        "cgroup_attribution differed between the samplers [samplers.{merged}] \
                         replaces ({}); it has one setting for every part, taken as on",
                        list.join(", ")
                    ));
                }
                section.set_cgroup_attribution(attribution);
            }
            section.set_enabled(any_on);
            self.samplers.insert(merged.to_string(), section);
        }
        warnings
    }

    /// A warning for each section that names no known sampler, and for each
    /// part switch set on a sampler that has no such part (`counts` on
    /// `blockio`, say), which would otherwise be ignored without a word.
    fn unknown_names(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let mut names: Vec<&String> = self.samplers.keys().collect();
        names.sort();
        for name in names {
            if !crate::analysis::extract::context::EXPECTED_SUBSYSTEMS.contains(&name.as_str()) {
                warnings.push(format!(
                    "[samplers.{name}] names no known sampler and is ignored"
                ));
                continue;
            }
            let valid: Vec<&str> = MERGED_SAMPLERS
                .iter()
                .filter(|(merged, _)| merged == name)
                .flat_map(|(_, parts)| parts.iter().map(|(_, part, _)| *part))
                .chain(
                    SAMPLER_PARTS
                        .iter()
                        .filter(|(sampler, _)| sampler == name)
                        .flat_map(|(_, parts)| parts.iter().copied()),
                )
                .collect();
            for part in self.samplers[name].parts_set() {
                if !valid.contains(&part) {
                    warnings.push(format!(
                        "[samplers.{name}] {part} is ignored: {name} has no part named {part}"
                    ));
                }
            }
        }
        for part in self.defaults.parts_set() {
            warnings.push(format!(
                "[defaults] {part} is ignored: parts are set per sampler"
            ));
        }
        warnings
    }

    /// Whether `part` of sampler `name` is on: its section's switch, else
    /// on, or off for a part in `OPT_IN_PARTS`. The sampler's own `enabled`
    /// gates every part.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn part(&self, name: &str, part: &str) -> bool {
        self.samplers
            .get(name)
            .and_then(|v| v.part(part))
            .unwrap_or_else(|| !OPT_IN_PARTS.contains(&(name, part)))
    }

    pub fn log(&self) -> &Log {
        &self.log
    }

    /// The config files read, main file first, in the order applied.
    pub fn files(&self) -> &[std::path::PathBuf] {
        &self.files
    }

    pub fn general(&self) -> &General {
        &self.general
    }

    #[cfg(target_os = "linux")]
    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    pub fn external_metrics(&self) -> &ExternalMetrics {
        &self.external_metrics
    }

    /// The configured AMD GPU performance level for `name`, falling back to the
    /// `defaults` section. `None` means leave the GPU power state untouched.
    /// Only consumed by the Linux-only `gpu_amd_pmu` sampler.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn gpu_perf_level(&self, name: &str) -> Option<String> {
        self.samplers
            .get(name)
            .and_then(|v| v.gpu_perf_level())
            .or_else(|| self.defaults.gpu_perf_level())
            .map(|s| s.to_string())
    }

    /// The configured read interval for `name` (per-sampler override, falling
    /// back to the `defaults` section). `None` if unset anywhere, in which case
    /// the sampler applies its own built-in default. Consumed by samplers that
    /// read cost-bearing sources off the sample cycle (`drivehealth`,
    /// `filesystem`, `memory_cgroup`, GPU PMUs, `gpu_amd_sysfs`, `hw_sensors`,
    /// and `cpu_bandwidth`'s cpuset walk). `clock_sync` and `memory_edac` also
    /// use it, for reads made on the sample cycle.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn sampler_interval(&self, name: &str) -> Option<std::time::Duration> {
        self.samplers
            .get(name)
            .and_then(|v| v.interval())
            .or_else(|| self.defaults.interval())
            .and_then(|s| s.parse::<humantime::Duration>().ok())
            .map(|d| *d)
    }

    /// Whether `name` attributes its events to the calling thread's cgroup
    /// (per-sampler override, falling back to the `defaults` section, then
    /// off). The request-path samplers (`ext4_ops`, `xfs_log`,
    /// `memory_pagecache`) and `memory_writeback` read it this way: with it
    /// off, the `cgroup_*` series are absent and the path is not in the
    /// loaded program. The samplers whose per-cgroup series predate the
    /// option (`cpu_usage`, `cpu_perf`, `cpu_tlb_flush`, `scheduler`,
    /// `syscall`) default it on; see `cgroup_attribution_or`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn cgroup_attribution(&self, name: &str) -> bool {
        self.cgroup_attribution_or(name, false)
    }

    /// `cgroup_attribution` for a sampler whose own default is `default`
    /// when neither its section nor `[defaults]` says: `cpu_perf` keeps its
    /// per-cgroup series on unless asked, since the cgroups dashboard's IPC
    /// comes from them.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn cgroup_attribution_or(&self, name: &str, default: bool) -> bool {
        self.samplers
            .get(name)
            .and_then(|v| v.cgroup_attribution())
            .or_else(|| self.defaults.cgroup_attribution())
            .unwrap_or(default)
    }

    /// Whether `name` exports its per-task accounting as per-task series
    /// (per-sampler override, falling back to the `defaults` section, then
    /// off). Consumed by `cpu_usage`: with it off, `task_cpu_usage` is
    /// absent and the task-metadata events are not sent, while the per-task
    /// accounting the host and cgroup totals rely on still runs.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn task_attribution(&self, name: &str) -> bool {
        self.samplers
            .get(name)
            .and_then(|v| v.task_attribution())
            .or_else(|| self.defaults.task_attribution())
            .unwrap_or(false)
    }

    /// How long a task must have lived before `name` exports its per-task
    /// series (per-sampler override, falling back to the `defaults` section,
    /// then one second). Consumed by `cpu_usage`: a younger task's labels
    /// are held back, so it has no `task_cpu_usage` series. With
    /// `snapshot_format = "v2"`, `cpu_usage` uses 0 instead, so this is the
    /// configured value, not necessarily the one in effect.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn task_min_lifetime(&self, name: &str) -> std::time::Duration {
        self.samplers
            .get(name)
            .and_then(|v| v.task_min_lifetime())
            .or_else(|| self.defaults.task_min_lifetime())
            .and_then(|s| s.parse::<humantime::Duration>().ok())
            .map_or(std::time::Duration::from_secs(1), |d| *d)
    }

    /// Whether `name` keeps and exports a CPU total per process
    /// (per-sampler override, falling back to the `defaults` section, then
    /// to `task_attribution`). Consumed by `cpu_usage`: with it off,
    /// `process_cpu_usage` is absent, the process-metadata events are not
    /// sent, and the per-process maps are not created.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn process_attribution(&self, name: &str) -> bool {
        self.samplers
            .get(name)
            .and_then(|v| v.process_attribution())
            .or_else(|| self.defaults.process_attribution())
            .unwrap_or_else(|| self.task_attribution(name))
    }

    /// Whether `name` publishes every slab cache (`caches = "all"`, the
    /// default) rather than the fixed set (`caches = "fixed"`). Read from the
    /// sampler's own section only; `Sampler::check` has already refused any
    /// other value. Consumed by `memory_slabinfo`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn all_caches(&self, name: &str) -> bool {
        self.samplers
            .get(name)
            .and_then(|v| v.caches())
            .is_none_or(|caches| caches == "all")
    }

    pub fn enabled(&self, name: &str) -> bool {
        // Opt-in-only samplers are never turned on by the `[defaults]` fallback:
        // they require explicit `enabled = true` in their own section. These are
        // costly/privileged enough that an absent or commented-out config must
        // not accidentally enable them (e.g. `gpu_amd_pmu` needs CAP_PERFMON,
        // takes an exclusive per-GPU profiling lock, and spins an HSA thread at
        // ~100% of one core).
        let enabled = if OPT_IN_SAMPLERS.contains(&name) {
            self.samplers
                .get(name)
                .and_then(|v| v.enabled())
                .unwrap_or(false)
        } else {
            self.samplers
                .get(name)
                .and_then(|v| v.enabled())
                .unwrap_or(self.defaults.enabled().unwrap_or(enabled()))
        };

        if enabled {
            debug!("'{name}' sampler is enabled");
        } else {
            debug!("'{name}' sampler is not enabled");
        }

        enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn config(toml: &str) -> Config {
        toml::from_str(toml).expect("valid config")
    }

    mod dropins {
        use super::*;
        use crate::common::config_files::test_support::ConfigDir;

        fn load(c: &ConfigDir) -> Config {
            Config::load(&c.path()).expect("loads")
        }

        #[test]
        fn a_dropin_overrides_a_scalar_in_the_main_file() {
            let c = ConfigDir::new("agent", "[general]\nttl = \"10ms\"\n");
            c.dropin("50-ttl.toml", "[general]\nttl = \"20ms\"\n");
            assert_eq!(load(&c).general().ttl(), Duration::from_millis(20));
        }

        /// Fails if the drop-ins are applied in any order but byte-wise
        /// lexical order of file name.
        #[test]
        fn dropins_apply_in_lexical_order() {
            let c = ConfigDir::new("agent", "");
            // Written in the reverse of the order they apply.
            c.dropin("20-on.toml", "[samplers.syscall]\nenabled = true\n");
            c.dropin("10-off.toml", "[samplers.syscall]\nenabled = false\n");
            let config = load(&c);
            assert!(config.enabled("syscall"));
            let names: Vec<_> = config
                .files()
                .iter()
                .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            assert_eq!(names, ["agent.toml", "10-off.toml", "20-on.toml"]);
        }

        /// Fails if a drop-in's table replaces the main file's instead of
        /// merging into it, at either level.
        #[test]
        fn a_dropin_sampler_section_keeps_the_main_files_other_sections() {
            let c = ConfigDir::new(
                "agent",
                "[samplers.cpu_perf]\nenabled = false\n[samplers.syscall]\nenabled = false\n",
            );
            c.dropin(
                "50-perf.toml",
                "[samplers.cpu_perf]\ncgroup_attribution = true\n",
            );
            let config = load(&c);
            assert!(!config.enabled("syscall"), "the other [samplers.*] kept");
            assert!(!config.enabled("cpu_perf"), "the section's other keys kept");
            assert!(
                config.cgroup_attribution("cpu_perf"),
                "the drop-in's key added"
            );
        }

        #[test]
        fn a_dropin_array_replaces_the_main_files_array() {
            let c = ConfigDir::new(
                "agent",
                "[general]\npmu_priority = [\"cpu_perf\", \"cpu_l3\"]\n",
            );
            c.dropin("50-pmu.toml", "[general]\npmu_priority = [\"cpu_l3\"]\n");
            assert_eq!(load(&c).general().pmu_priority(), ["cpu_l3".to_string()]);
        }

        #[test]
        fn files_not_ending_in_toml_and_hidden_files_are_ignored() {
            let c = ConfigDir::new("agent", "");
            c.dropin(
                "50-off.toml.dpkg-old",
                "[samplers.syscall]\nenabled = false\n",
            );
            c.dropin("50-off.conf", "[samplers.syscall]\nenabled = false\n");
            c.dropin(".50-off.toml", "[samplers.syscall]\nenabled = false\n");
            let config = load(&c);
            assert!(config.enabled("syscall"));
            assert_eq!(config.files(), [c.path().to_path_buf()]);
        }

        #[test]
        fn a_missing_dropin_directory_is_not_an_error() {
            let c = ConfigDir::new("agent", "[samplers.syscall]\nenabled = false\n");
            let config = load(&c);
            assert!(!config.enabled("syscall"));
            assert_eq!(config.files(), [c.path().to_path_buf()]);
        }

        #[test]
        fn a_parse_error_names_the_dropin_file() {
            let c = ConfigDir::new("agent", "");
            let bad = c.dropin("50-bad.toml", "[samplers.syscall\n");
            let err = Config::load(&c.path()).err().expect("parse error");
            assert!(err.contains(&bad.display().to_string()), "{err}");
        }

        /// The old sampler names in a drop-in are translated once, on the
        /// merged result, also when the main file has the merged sampler's
        /// section empty, as the reference config does.
        #[test]
        fn merged_sampler_translation_runs_on_the_merged_result() {
            let c = ConfigDir::new("agent", "[samplers.blockio]\n");
            c.dropin(
                "50-old.toml",
                "[samplers.blockio_latency]\nenabled = false\n",
            );
            let config = load(&c);
            assert!(config.part("blockio", "requests"));
            assert!(!config.part("blockio", "latency"));

            // The reference config as the main file.
            let c = ConfigDir::new("agent", include_str!("../../../config/agent.toml"));
            c.dropin(
                "50-old.toml",
                "[samplers.syscall_latency]\nenabled = false\n",
            );
            let config = load(&c);
            assert!(config.part("syscall", "counts"));
            assert!(!config.part("syscall", "latency"));
        }

        /// A file that fails alone for a reason the merge resolves (a
        /// `niceness` without `policy = "normal"`) does not hide the merged
        /// config's own error.
        #[test]
        fn a_type_error_with_dropins_names_the_failing_key() {
            let c = ConfigDir::new("agent", "[scheduler]\npolicy = \"normal\"\n");
            c.dropin("10-nice.toml", "[scheduler]\nniceness = 5\n");
            c.dropin("20-ttl.toml", "[general]\nttl = 5\n");
            let err = Config::load(&c.path()).err().expect("type error");
            assert!(err.contains("general.ttl"), "{err}");
            assert!(!err.contains("niceness"), "{err}");
        }

        /// A merged sampler's section that sets something still wins over an
        /// old section, as in a single file.
        #[test]
        fn a_non_empty_merged_section_still_wins() {
            let c = ConfigDir::new("agent", "[samplers.blockio]\nenabled = false\n");
            c.dropin(
                "50-old.toml",
                "[samplers.blockio_latency]\nenabled = true\n",
            );
            assert!(!load(&c).enabled("blockio"));
        }
    }

    /// The file the packages install at `/etc/rezolus/agent.toml`
    /// (`config/etc/agent.toml`) sets nothing: it deserializes to the same
    /// config as an empty file.
    #[test]
    fn the_installed_etc_file_is_an_empty_config() {
        let text = include_str!("../../../config/etc/agent.toml");
        let table: toml::Table = text.parse().expect("parses");
        assert!(
            table.is_empty(),
            "sets {:?}",
            table.keys().collect::<Vec<_>>()
        );
        let installed = config(text);
        let bare = config("");
        assert_eq!(installed.general().ttl(), bare.general().ttl());
        for &name in crate::analysis::extract::context::EXPECTED_SUBSYSTEMS {
            assert_eq!(installed.enabled(name), bare.enabled(name), "{name}");
        }
    }

    #[test]
    fn cgroup_attribution_is_off_unless_asked_for() {
        let c = config("[samplers.ext4_ops]\nenabled = true\n");
        assert!(!c.cgroup_attribution("ext4_ops"), "off by default");
        let c = config("[samplers.ext4_ops]\nenabled = true\ncgroup_attribution = true\n");
        assert!(c.cgroup_attribution("ext4_ops"));
        assert!(!c.cgroup_attribution("xfs_log"), "per sampler");
        // The defaults section is a fallback, and a sampler can opt back out.
        let c = config(
            "[defaults]\ncgroup_attribution = true\n[samplers.xfs_log]\ncgroup_attribution = false\n",
        );
        assert!(c.cgroup_attribution("ext4_ops"));
        assert!(!c.cgroup_attribution("xfs_log"));
    }

    /// An old section keeps its meaning: each part is the old sampler's
    /// resolved enable, the merged sampler is on when any part is, and an
    /// old `cgroup_attribution` carries over.
    #[test]
    fn old_sections_of_a_merged_sampler_are_translated() {
        fn translated(toml: &str) -> (Config, Vec<String>) {
            let mut c = config(toml);
            let w = c.translate_merged_samplers();
            (c, w)
        }

        // No old section: nothing changes, and every part is on.
        let (c, w) = translated("");
        assert!(w.is_empty());
        assert!(c.enabled("syscall"));
        assert!(c.part("syscall", "counts") && c.part("syscall", "latency"));

        // One part switched off.
        let (c, w) = translated("[samplers.syscall_latency]\nenabled = false\n");
        assert_eq!(w.len(), 1);
        assert!(c.enabled("syscall"));
        assert!(c.part("syscall", "counts"));
        assert!(!c.part("syscall", "latency"));

        // Both off: the merged sampler is off.
        let (c, _) = translated(
            "[samplers.syscall_counts]\nenabled = false\n[samplers.syscall_latency]\nenabled = false\n",
        );
        assert!(!c.enabled("syscall"));

        // [defaults] off, one old sampler on: only that part, and an absent
        // old section follows [defaults] rather than turning its part on.
        let (c, _) =
            translated("[defaults]\nenabled = false\n[samplers.syscall_counts]\nenabled = true\n");
        assert!(c.enabled("syscall"));
        assert!(c.part("syscall", "counts"));
        assert!(!c.part("syscall", "latency"));

        // cgroup_attribution carries over from the part that had a cgroup
        // path, and only from that one.
        let (c, _) = translated("[samplers.syscall_counts]\ncgroup_attribution = false\n");
        assert!(!c.cgroup_attribution_or("syscall", true));
        let (c, w) = translated("[samplers.syscall_latency]\ncgroup_attribution = false\n");
        assert!(c.cgroup_attribution_or("syscall", true));
        assert!(w
            .iter()
            .any(|w| w.contains("cgroup_attribution is ignored")));

        // A section for the merged sampler wins; the old one is reported.
        let (c, w) = translated(
            "[samplers.syscall]\nlatency = true\n[samplers.syscall_latency]\nenabled = false\n",
        );
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("ignored"));
        assert!(c.part("syscall", "latency"));
    }

    #[test]
    fn old_scheduler_sections_are_translated() {
        let mut c = config("[samplers.cpu_migrations]\nenabled = false\n");
        c.translate_merged_samplers();
        assert!(c.enabled("scheduler"));
        assert!(c.part("scheduler", "runqueue"));
        assert!(!c.part("scheduler", "migrations"));

        // Both old samplers had a cgroup_attribution and the merged sampler
        // has one. Each part's is what its old sampler resolved (an absent
        // section defaults on); if they differ it is on, and reported.
        let mut c = config("[samplers.cpu_migrations]\ncgroup_attribution = false\n");
        let w = c.translate_merged_samplers();
        assert!(c.cgroup_attribution_or("scheduler", true));
        assert!(w.iter().any(|w| w.contains("differed")));

        let mut c = config(
            "[samplers.scheduler_runqueue]\ncgroup_attribution = false\n[samplers.cpu_migrations]\ncgroup_attribution = false\n",
        );
        let w = c.translate_merged_samplers();
        assert!(!c.cgroup_attribution_or("scheduler", true));
        assert!(!w.iter().any(|w| w.contains("differed")));

        // [defaults] off and one old sampler on: they differ, so it is on.
        let mut c = config(
            "[defaults]\ncgroup_attribution = false\n[samplers.scheduler_runqueue]\ncgroup_attribution = true\n",
        );
        let w = c.translate_merged_samplers();
        assert!(c.cgroup_attribution_or("scheduler", false));
        assert!(w.iter().any(|w| w.contains("differed")));

        // A part that is off does not count.
        let mut c = config(
            "[samplers.scheduler_runqueue]\ncgroup_attribution = false\n[samplers.cpu_migrations]\nenabled = false\n",
        );
        let w = c.translate_merged_samplers();
        assert!(!c.cgroup_attribution_or("scheduler", true));
        assert!(!w.iter().any(|w| w.contains("differed")));
    }

    #[test]
    fn old_blockio_sections_are_translated() {
        let mut c = config("[samplers.blockio_latency]\nenabled = false\n");
        let w = c.translate_merged_samplers();
        assert_eq!(w.len(), 1);
        assert!(c.enabled("blockio"));
        assert!(c.part("blockio", "requests"));
        assert!(!c.part("blockio", "latency"));
    }

    #[test]
    fn unknown_sections_and_parts_are_reported() {
        let c = config(
            "[samplers.not_a_sampler]\nenabled = true\n[samplers.blockio]\ncounts = false\nlatency = false\n[samplers.syscall]\ncounts = false\n",
        );
        let w = c.unknown_names();
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("blockio") && w[0].contains("counts"));
        assert!(w[1].contains("not_a_sampler"));
    }

    /// The reference config (`config/agent.toml`, which the deb and the rpm
    /// install as `/usr/share/doc/rezolus/examples/agent.toml`) documents the
    /// defaults and must not change them: every sampler is enabled, attributed and
    /// paced the same with it as with an empty config.
    #[test]
    fn the_packaged_config_changes_no_default() {
        let packaged = config(include_str!("../../../config/agent.toml"));
        let bare = config("");
        for &name in crate::analysis::extract::context::EXPECTED_SUBSYSTEMS {
            assert_eq!(
                packaged.enabled(name),
                bare.enabled(name),
                "{name}: enabled"
            );
            assert_eq!(
                packaged.cgroup_attribution(name),
                bare.cgroup_attribution(name),
                "{name}: cgroup_attribution"
            );
            assert_eq!(
                packaged.cgroup_attribution_or(name, true),
                bare.cgroup_attribution_or(name, true),
                "{name}: cgroup_attribution for a default-on sampler"
            );
            assert_eq!(
                packaged.task_attribution(name),
                bare.task_attribution(name),
                "{name}: task_attribution"
            );
            assert_eq!(
                packaged.task_min_lifetime(name),
                bare.task_min_lifetime(name),
                "{name}: task_min_lifetime"
            );
            assert_eq!(
                packaged.process_attribution(name),
                bare.process_attribution(name),
                "{name}: process_attribution"
            );
            assert_eq!(
                packaged.sampler_interval(name),
                bare.sampler_interval(name),
                "{name}: interval"
            );
            assert_eq!(
                packaged.all_caches(name),
                bare.all_caches(name),
                "{name}: caches"
            );
            assert_eq!(
                packaged.gpu_perf_level(name),
                bare.gpu_perf_level(name),
                "{name}: gpu_perf_level"
            );
        }
    }

    #[test]
    fn a_sampler_can_default_cgroup_attribution_on() {
        let c = config("[samplers.cpu_perf]\n");
        assert!(c.cgroup_attribution_or("cpu_perf", true), "its own default");
        let c = config("[samplers.cpu_perf]\ncgroup_attribution = false\n");
        assert!(!c.cgroup_attribution_or("cpu_perf", true), "section wins");
        let c = config("[defaults]\ncgroup_attribution = false\n");
        assert!(
            !c.cgroup_attribution_or("cpu_perf", true),
            "defaults win over the sampler's own"
        );
    }

    #[test]
    fn every_slab_cache_is_published_unless_the_fixed_set_is_asked_for() {
        assert!(config("").all_caches("memory_slabinfo"), "all by default");
        let c = config("[samplers.memory_slabinfo]\ncaches = \"fixed\"\n");
        assert!(!c.all_caches("memory_slabinfo"));
        let c = config("[samplers.memory_slabinfo]\ncaches = \"all\"\n");
        assert!(c.all_caches("memory_slabinfo"));
    }

    #[test]
    fn caches_is_refused_outside_the_slabinfo_section_and_for_unknown_values() {
        let c = config("[defaults]\ncaches = \"fixed\"\n");
        assert!(c.defaults.check_caches("default").is_err());
        let c = config("[samplers.memory_meminfo]\ncaches = \"fixed\"\n");
        assert!(c.samplers["memory_meminfo"]
            .check_caches("memory_meminfo")
            .is_err());
        let c = config("[samplers.memory_slabinfo]\ncaches = \"some\"\n");
        assert!(c.samplers["memory_slabinfo"]
            .check_caches("memory_slabinfo")
            .is_err());
        let c = config("[samplers.memory_slabinfo]\ncaches = \"fixed\"\n");
        assert!(c.samplers["memory_slabinfo"]
            .check_caches("memory_slabinfo")
            .is_ok());
    }

    #[test]
    fn task_attribution_is_off_unless_asked_for() {
        let c = config("[samplers.cpu_usage]\n");
        assert!(!c.task_attribution("cpu_usage"), "off by default");
        let c = config("[samplers.cpu_usage]\ntask_attribution = true\n");
        assert!(c.task_attribution("cpu_usage"));
        let c = config("[defaults]\ntask_attribution = true\n");
        assert!(c.task_attribution("cpu_usage"), "defaults fallback");
        // Independent of cgroup attribution.
        assert!(!c.cgroup_attribution("cpu_usage"));
    }

    #[test]
    fn task_min_lifetime_is_one_second_unless_set() {
        use std::time::Duration;
        let c = config("");
        assert_eq!(c.task_min_lifetime("cpu_usage"), Duration::from_secs(1));
        let c = config("[samplers.cpu_usage]\ntask_min_lifetime = \"0s\"\n");
        assert_eq!(c.task_min_lifetime("cpu_usage"), Duration::ZERO);
        let c = config("[defaults]\ntask_min_lifetime = \"5s\"\n");
        assert_eq!(
            c.task_min_lifetime("cpu_usage"),
            Duration::from_secs(5),
            "defaults fallback"
        );
    }

    #[test]
    fn process_attribution_follows_task_attribution_unless_set() {
        let c = config("[samplers.cpu_usage]\n");
        assert!(!c.process_attribution("cpu_usage"), "off by default");
        let c = config("[samplers.cpu_usage]\nprocess_attribution = true\n");
        assert!(c.process_attribution("cpu_usage"));
        assert!(!c.task_attribution("cpu_usage"), "does not imply task");
        let c = config("[defaults]\nprocess_attribution = true\n");
        assert!(c.process_attribution("cpu_usage"), "defaults fallback");
        let c = config("[samplers.cpu_usage]\ntask_attribution = true\n");
        assert!(c.process_attribution("cpu_usage"), "follows task");
        let c = config("[defaults]\ntask_attribution = true\n");
        assert!(
            c.process_attribution("cpu_usage"),
            "follows task in defaults"
        );
        let c =
            config("[samplers.cpu_usage]\ntask_attribution = true\nprocess_attribution = false\n");
        assert!(!c.process_attribution("cpu_usage"), "section wins");
        let c = config(
            "[defaults]\nprocess_attribution = false\n[samplers.cpu_usage]\ntask_attribution = true\n",
        );
        assert!(
            !c.process_attribution("cpu_usage"),
            "defaults win over task"
        );
        let c = config(
            "[defaults]\ntask_attribution = true\n[samplers.cpu_usage]\ntask_attribution = false\n",
        );
        assert!(
            !c.process_attribution("cpu_usage"),
            "follows task as resolved for the sampler"
        );
    }

    #[test]
    fn opt_in_sampler_off_when_section_absent() {
        // [defaults] enabled = true, but the opt-in sampler has no section.
        let c = config("[defaults]\nenabled = true\n");
        for name in OPT_IN_SAMPLERS {
            assert!(!c.enabled(name), "{name} must not follow defaults=true");
        }
        // A normal sampler does follow defaults=true.
        assert!(c.enabled("cpu_usage"));
        assert!(c.enabled("hw_sensors"));
    }

    #[test]
    fn opt_in_sampler_off_when_section_present_without_enabled() {
        // Section present but no explicit `enabled` -> still off.
        for name in OPT_IN_SAMPLERS {
            let c = config(&format!(
                "[defaults]\nenabled = true\n\n[samplers.{name}]\n"
            ));
            assert!(!c.enabled(name));
        }
    }

    #[test]
    fn opt_in_sampler_on_only_when_explicitly_enabled() {
        for name in OPT_IN_SAMPLERS {
            for default in [true, false] {
                let c = config(&format!(
                    "[defaults]\nenabled = {default}\n\n[samplers.{name}]\nenabled = true\n"
                ));
                assert!(c.enabled(name));
            }
        }
    }

    #[test]
    fn hw_sensors_takes_its_interval_and_can_be_turned_off() {
        let c = config("[samplers.hw_sensors]\ninterval = \"7s\"\n");
        assert!(c.enabled("hw_sensors"));
        assert_eq!(
            c.sampler_interval("hw_sensors"),
            Some(Duration::from_secs(7))
        );
        let c = config("[samplers.hw_sensors]\nenabled = false\n");
        assert!(!c.enabled("hw_sensors"));
        let c = config("[defaults]\nenabled = false\n");
        assert!(!c.enabled("hw_sensors"));
    }

    #[test]
    fn syscall_counts_errors_only_when_turned_on() {
        let c = config("");
        assert!(!c.part("syscall", "errors"));
        assert!(c.part("syscall", "counts"));
        assert!(c.part("syscall", "latency"));
        let c = config("[samplers.syscall]\n");
        assert!(!c.part("syscall", "errors"));
        let c = config("[samplers.syscall]\nerrors = true\nlatency = false\n");
        assert!(c.part("syscall", "errors"));
        assert!(!c.part("syscall", "latency"));
        assert!(c.part("syscall", "counts"));
        assert!(c.unknown_names().is_empty(), "{:?}", c.unknown_names());
        // only syscall has the part
        let c = config("[samplers.blockio]\nerrors = true\n");
        let w = c.unknown_names();
        assert!(w.len() == 1 && w[0].contains("errors"), "{w:?}");
    }

    #[test]
    fn hw_sensors_reads_corsair_axi_unless_turned_off() {
        let c = config("");
        assert!(c.part("hw_sensors", "corsair_axi"));
        let c = config("[samplers.hw_sensors]\ncorsair_axi = false\n");
        assert!(c.enabled("hw_sensors"));
        assert!(!c.part("hw_sensors", "corsair_axi"));
        assert!(c.unknown_names().is_empty(), "{:?}", c.unknown_names());
        let c = config("[samplers.cpu_usage]\ncorsair_axi = false\n");
        let w = c.unknown_names();
        assert!(w.len() == 1 && w[0].contains("corsair_axi"), "{w:?}");
    }

    #[test]
    fn opt_in_sampler_off_when_explicitly_disabled() {
        for name in OPT_IN_SAMPLERS {
            let c = config(&format!("[samplers.{name}]\nenabled = false\n"));
            assert!(!c.enabled(name));
        }
    }

    #[test]
    fn defaults_false_disables_normal_samplers() {
        let c = config("[defaults]\nenabled = false\n");
        assert!(!c.enabled("cpu_usage"));
        // Opt-in sampler is still off too.
        assert!(!c.enabled("gpu_amd_pmu"));
    }

    #[test]
    fn sampler_interval_override_defaults_and_absent() {
        // Per-sampler override wins.
        let c = config("[samplers.drivehealth]\ninterval = \"30s\"\n");
        assert_eq!(
            c.sampler_interval("drivehealth"),
            Some(Duration::from_secs(30))
        );

        // Falls back to the [defaults] section.
        let c = config("[defaults]\ninterval = \"90s\"\n");
        assert_eq!(
            c.sampler_interval("drivehealth"),
            Some(Duration::from_secs(90))
        );

        // Unset anywhere -> None (sampler applies its own default).
        let c = config("[defaults]\nenabled = true\n");
        assert_eq!(c.sampler_interval("drivehealth"), None);
    }
}
