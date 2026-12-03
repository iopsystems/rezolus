use crate::common::HISTOGRAM_GROUPING_POWER;
use clap::ArgMatches;
use std::path::PathBuf;

use serde::Deserialize;

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;

mod general;
mod log;
mod prometheus;

use general::General;
use log::Log;
use prometheus::Prometheus;

fn disabled() -> bool {
    false
}

fn enabled() -> bool {
    true
}

fn histogram_grouping_power() -> u8 {
    HISTOGRAM_GROUPING_POWER
}

fn listen() -> String {
    "0.0.0.0:4242".into()
}

/// The agent on the same host. Matches `config/exporter.toml`, so the installed
/// `/etc/rezolus/exporter.toml` can set nothing.
fn source() -> String {
    "127.0.0.1:4241".into()
}

fn interval() -> String {
    "1s".into()
}

#[derive(Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    general: General,
    #[serde(default)]
    log: Log,
    /// The files `load` read, in the order they were applied.
    #[serde(skip)]
    files: Vec<PathBuf>,
    #[serde(default)]
    prometheus: Prometheus,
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

        config.prometheus().check();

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

    pub fn prometheus(&self) -> &Prometheus {
        &self.prometheus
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
                "exporter",
                "[general]\ninterval = \"5s\"\nsource = \"10.0.0.1:4241\"\n",
            );
            c.dropin("50-interval.toml", "[general]\ninterval = \"2s\"\n");
            let config = load(&c);
            assert_eq!(config.general().interval().to_string(), "2s");
            assert_eq!(config.general().target().to_string(), "10.0.0.1:4241");
        }

        #[test]
        fn dropins_apply_in_lexical_order() {
            let c = ConfigDir::new("exporter", "");
            c.dropin("20.toml", "[general]\ninterval = \"3s\"\n");
            c.dropin("10.toml", "[general]\ninterval = \"2s\"\n");
            let config = load(&c);
            assert_eq!(config.general().interval().to_string(), "3s");
            assert_eq!(config.files().len(), 3);
        }

        #[test]
        fn non_toml_files_and_a_missing_directory_are_ignored() {
            let c = ConfigDir::new("exporter", "");
            assert_eq!(load(&c).files(), [c.path().to_path_buf()]);
            c.dropin("50.toml.rpmnew", "[general]\ninterval = \"2s\"\n");
            let config = load(&c);
            assert_eq!(config.general().interval().to_string(), "1s");
            assert_eq!(config.files(), [c.path().to_path_buf()]);
        }

        #[test]
        fn a_parse_error_names_the_dropin_file() {
            let c = ConfigDir::new("exporter", "");
            let bad = c.dropin("50-bad.toml", "[general\n");
            let err = Config::load(&c.path()).err().expect("parse error");
            assert!(err.contains(&bad.display().to_string()), "{err}");
        }
    }

    /// The file the packages install at `/etc/rezolus/exporter.toml`
    /// (`config/etc/exporter.toml`) sets nothing.
    #[test]
    fn the_installed_etc_file_is_an_empty_config() {
        let text = include_str!("../../../config/etc/exporter.toml");
        let table: toml::Table = text.parse().expect("parses");
        assert!(
            table.is_empty(),
            "sets {:?}",
            table.keys().collect::<Vec<_>>()
        );
        let _: Config = toml::from_str(text).expect("deserializes");
    }

    /// The reference config (`config/exporter.toml`, installed as
    /// documentation) documents the defaults and changes none of them, so
    /// replacing it at `/etc/rezolus/exporter.toml` with a file that sets
    /// nothing changes no behaviour.
    #[test]
    fn the_reference_config_changes_no_default() {
        let reference: Config =
            toml::from_str(include_str!("../../../config/exporter.toml")).expect("parses");
        let bare: Config = toml::from_str("").expect("parses");
        let (r, b) = (reference.general(), bare.general());
        assert_eq!(r.interval(), b.interval());
        assert_eq!(r.listen(), b.listen());
        assert_eq!(r.target(), b.target());
        let (r, b) = (reference.prometheus(), bare.prometheus());
        assert_eq!(r.histograms(), b.histograms());
        assert_eq!(r.histogram_grouping_power(), b.histogram_grouping_power());
        assert_eq!(r.summaries(), b.summaries());
        assert_eq!(
            format!("{:?}", reference.log().level()),
            format!("{:?}", bare.log().level())
        );
    }
}
