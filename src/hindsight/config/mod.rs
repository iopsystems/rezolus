use clap::ArgMatches;
use serde::Deserialize;

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

mod general;
mod log;

use general::General;
use log::Log;

/// The agent on the same host. Matches `config/hindsight.toml`, so the installed
/// `/etc/rezolus/hindsight.toml` can set nothing.
fn source() -> String {
    "127.0.0.1:4241".into()
}

fn interval() -> String {
    "1s".into()
}

fn duration() -> String {
    "15m".into()
}

/// Where a snapshot lands when the operator does not choose.
///
/// `/var/lib/rezolus`, per FHS "variable state information" — the conventional
/// home for a daemon's own data, as `/var/lib/prometheus` is. It was
/// `/tmp/rezolus.rez`, which is tmpfs on most modern distributions and cleared
/// at boot. A dendro archive since 6.0.
fn output() -> String {
    format!("{DEFAULT_STATE_DIR}/rezolus.dendro")
}

/// The directory the rolling buffer lives in.
///
/// `$STATE_DIRECTORY` when systemd set it — the unit declares
/// `StateDirectory=rezolus`, so systemd creates the directory with ownership
/// matching `User=rezolus` and names it here. Falling back to
/// [`DEFAULT_STATE_DIR`] covers a daemon run by hand.
///
/// **Deliberately not derived from `output`.** It was `dirname(output)`, which
/// conflated two different things: `output` is an artifact the operator keeps
/// and chooses the location of, while the buffer is working state that can be
/// gigabytes and is rewritten continuously. Tying them meant any sensible
/// choice of output path dragged the buffer along with it — and with the old
/// `/tmp` default, dragged a multi-gigabyte rolling buffer into tmpfs, which
/// is RAM. That defeats the reason hindsight exists: it keeps more history
/// than you would hold in memory, at the cost of disk.
fn buffer_dir() -> String {
    std::env::var("STATE_DIRECTORY")
        .ok()
        .filter(|s| !s.is_empty())
        // systemd passes a colon-separated list when several are declared.
        // One is declared, but taking the first is what makes that true rather
        // than assumed.
        .and_then(|s| s.split(':').next().map(str::to_string))
        .unwrap_or_else(|| DEFAULT_STATE_DIR.to_string())
}

/// FHS "variable state information". Used for both the buffer and the default
/// snapshot path when systemd has not named a state directory.
const DEFAULT_STATE_DIR: &str = "/var/lib/rezolus";

#[derive(Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    general: General,
    #[serde(default)]
    log: Log,
    /// The files `load` read, in the order they were applied.
    #[serde(skip)]
    files: Vec<PathBuf>,
}

impl TryFrom<ArgMatches> for Config {
    type Error = String;

    fn try_from(
        args: ArgMatches,
    ) -> Result<Self, <Self as std::convert::TryFrom<clap::ArgMatches>>::Error> {
        let config: PathBuf = args.get_one::<PathBuf>("CONFIG").unwrap().to_path_buf();
        match Config::load(&config) {
            Ok(c) => Ok(c),
            Err(error) => {
                eprintln!("error loading config file: {config:?}\n{error}");
                std::process::exit(1);
            }
        }
    }
}

impl Config {
    /// Read `path` and the drop-ins in its `<stem>.d/` directory
    /// ([`crate::common::config_files`]), then check the merged result.
    pub fn load(path: &dyn AsRef<Path>) -> Result<Self, String> {
        let loaded = crate::common::config_files::load::<Config>(path.as_ref())?;
        let mut config = loaded.config;
        config.files = loaded.files;

        config.general.check();

        Ok(config)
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
}

#[cfg(test)]
mod tests {
    use super::*;

    mod dropins {
        use super::*;
        use crate::common::config_files::test_support::ConfigDir;

        fn load(c: &ConfigDir) -> Config {
            Config::load(&c.path()).expect("loads")
        }

        #[test]
        fn a_dropin_overrides_a_scalar_and_keeps_the_rest_of_its_table() {
            let c = ConfigDir::new(
                "hindsight",
                "[general]\ninterval = \"5s\"\nsource = \"10.0.0.1:4241\"\n",
            );
            c.dropin("50-interval.toml", "[general]\ninterval = \"2s\"\n");
            let config = load(&c);
            assert_eq!(config.general().interval().to_string(), "2s");
            assert_eq!(config.general().source().to_string(), "10.0.0.1:4241");
        }

        #[test]
        fn dropins_apply_in_lexical_order() {
            let c = ConfigDir::new("hindsight", "");
            c.dropin("20.toml", "[general]\ninterval = \"3s\"\n");
            c.dropin("10.toml", "[general]\ninterval = \"2s\"\n");
            let config = load(&c);
            assert_eq!(config.general().interval().to_string(), "3s");
            assert_eq!(config.files().len(), 3);
        }

        #[test]
        fn non_toml_files_and_a_missing_directory_are_ignored() {
            let c = ConfigDir::new("hindsight", "");
            assert_eq!(load(&c).files(), [c.path().to_path_buf()]);
            c.dropin("50.toml.rpmnew", "[general]\ninterval = \"2s\"\n");
            let config = load(&c);
            assert_eq!(config.general().interval().to_string(), "1s");
            assert_eq!(config.files(), [c.path().to_path_buf()]);
        }

        #[test]
        fn a_parse_error_names_the_dropin_file() {
            let c = ConfigDir::new("hindsight", "");
            let bad = c.dropin("50-bad.toml", "[general\n");
            let err = Config::load(&c.path()).err().expect("parse error");
            assert!(err.contains(&bad.display().to_string()), "{err}");
        }
    }

    /// The file the packages install at `/etc/rezolus/hindsight.toml`
    /// (`config/etc/hindsight.toml`) sets nothing.
    #[test]
    fn the_installed_etc_file_is_an_empty_config() {
        let text = include_str!("../../../config/etc/hindsight.toml");
        let table: toml::Table = text.parse().expect("parses");
        assert!(
            table.is_empty(),
            "sets {:?}",
            table.keys().collect::<Vec<_>>()
        );
        let _: Config = toml::from_str(text).expect("deserializes");
    }

    /// The reference config (`config/hindsight.toml`, installed as
    /// documentation) documents the defaults and changes none of them.
    #[test]
    fn the_reference_config_changes_no_default() {
        let reference: Config =
            toml::from_str(include_str!("../../../config/hindsight.toml")).expect("parses");
        let bare: Config = toml::from_str("").expect("parses");
        let (r, b) = (reference.general(), bare.general());
        assert_eq!(r.interval(), b.interval());
        assert_eq!(r.duration(), b.duration());
        assert_eq!(r.source(), b.source());
        assert_eq!(r.output(), b.output());
        assert_eq!(r.buffer_dir(), b.buffer_dir());
        assert_eq!(r.listen(), b.listen());
        assert_eq!(r.segment_rows(), b.segment_rows());
        assert_eq!(
            format!("{:?}", reference.log().level()),
            format!("{:?}", bare.log().level())
        );
    }

    /// The buffer must not default into `/tmp`. It is tmpfs on most modern
    /// distributions, so a rolling buffer sized for a useful lookback would sit
    /// in RAM — which defeats the reason hindsight exists, and competes with
    /// the workload it is recording, on the same host, during the incident.
    #[test]
    fn neither_default_path_lands_in_tmp_or_on_tmpfs() {
        for path in [output(), buffer_dir()] {
            assert!(
                !path.starts_with("/tmp") && !path.starts_with("/run"),
                "{path} is tmpfs on most distributions"
            );
        }
    }

    /// `output` and `buffer_dir` are different kinds of thing — an artifact the
    /// operator keeps, and working state — so neither may be derived from the
    /// other. Pinned because the old code took `dirname(output)`, which is what
    /// dragged a multi-gigabyte buffer wherever the snapshot was pointed.
    #[test]
    fn the_buffer_directory_is_not_derived_from_the_output_path() {
        let cfg: Config = toml::from_str("[general]\noutput = \"/srv/captures/incident.dendro\"\n")
            .expect("config parses");
        assert_eq!(
            cfg.general().buffer_dir(),
            PathBuf::from(buffer_dir()),
            "moving `output` must not move the buffer"
        );
    }

    /// Any `output` not ending in `.dendro` is refused, naming the path,
    /// `.dendro`, and the 5.x hindsight that wrote such a path as a `.rez`.
    #[test]
    fn an_output_not_ending_in_dendro_is_refused() {
        for out in [
            "/var/lib/rezolus/rezolus.rez",
            "/srv/incident.parquet",
            "buffer",
            "incident.db",
            "out.dendro.tmp",
        ] {
            let err = general::check_output(Path::new(out)).unwrap_err();
            assert!(err.contains(out), "{err}");
            assert!(err.contains("ending in .dendro"), "{err}");
            assert!(err.contains("5.x hindsight (5.27.0 or later)"), "{err}");
            assert!(!err.contains("removed in 6.0"), "{err}");
        }
        assert!(general::check_output(Path::new("rezolus.dendro")).is_ok());
        assert!(general::check_output(Path::new(&output())).is_ok());
    }

    /// systemd names the state directory it created, and it must win over the
    /// compiled-in default — that is the whole mechanism by which a non-root
    /// service gets a writable directory under /var/lib.
    #[test]
    fn systemd_state_directory_is_honored_and_a_list_takes_the_first() {
        // Serialized against the other env-reading test by running both
        // assertions here: `std::env::set_var` is process-global, and these
        // would otherwise race under `cargo test`'s parallelism.
        temp_env_var("STATE_DIRECTORY", Some("/var/lib/rezolus"), || {
            assert_eq!(buffer_dir(), "/var/lib/rezolus");
        });
        // systemd passes a colon-separated list when several are declared.
        temp_env_var(
            "STATE_DIRECTORY",
            Some("/var/lib/first:/var/lib/second"),
            || {
                assert_eq!(buffer_dir(), "/var/lib/first");
            },
        );
        // Empty is not a path; fall back rather than creating a buffer at "".
        temp_env_var("STATE_DIRECTORY", Some(""), || {
            assert_eq!(buffer_dir(), DEFAULT_STATE_DIR);
        });
        temp_env_var("STATE_DIRECTORY", None, || {
            assert_eq!(buffer_dir(), DEFAULT_STATE_DIR);
        });
    }

    /// Set (or clear) an environment variable for the duration of `f`, then put
    /// it back. `set_var` is unsafe and process-global; this keeps the blast
    /// radius to one closure.
    fn temp_env_var(key: &str, value: Option<&str>, f: impl FnOnce()) {
        let previous = std::env::var(key).ok();
        unsafe {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        f();
        unsafe {
            match previous {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}
