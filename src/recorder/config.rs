use super::endpoint::{EndpointConfig, Protocol};

use clap::ArgMatches;
use reqwest::Url;
use serde::Deserialize;

use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Debug, Deserialize)]
struct TomlConfig {
    recording: RecordingSection,
    endpoints: Vec<EndpointConfig>,
}

#[derive(Debug, Deserialize)]
struct RecordingSection {
    interval: Option<String>,
    output: String,
    /// Kept so a config written for 5.x is refused by name: `dendro` is
    /// accepted, and every other value is refused by [`check_format`].
    #[serde(default)]
    format: Option<String>,
    /// As `format`: `separate = true` is refused (see [`refuse_separate`]).
    #[serde(default)]
    separate: Option<bool>,
}

pub struct RecordingConfig {
    pub interval: humantime::Duration,
    pub duration: Option<humantime::Duration>,
    pub verbose: u8,
    /// The `.dendro` archive to write. Always ends in `.dendro`: see
    /// [`check_output`].
    pub output: PathBuf,
    pub metadata: Vec<(String, String)>,
    /// Recording labels (`--label k=v`); `host` and `endpoint` are added.
    pub labels: Vec<(String, String)>,
    pub endpoints: Vec<EndpointConfig>,
    /// When set, record only while this command runs (perf-record style).
    pub command: Option<Vec<String>>,
    /// `--record-command-line`: put the wrapped command's full argument list
    /// in the `run_start` event's `details`. Off by default because an
    /// argument list can carry paths and tokens the recording's reader should
    /// not see; the event's `description` is only the program name.
    pub record_command_line: bool,
}

/// Default endpoint used when neither `--url` nor a positional URL is given.
const DEFAULT_URL: &str = "http://localhost:4241";

/// Default output file, used when neither `-o` nor a positional OUTPUT is
/// given.
const DEFAULT_OUTPUT: &str = "rezolus.dendro";

/// The output formats 5.x wrote and 6.x does not, by the name `--format` and
/// the output extension used for each.
const REMOVED_FORMATS: [&str; 3] = ["rez", "parquet", "raw"];

/// Where an output path came from, so a refusal quotes it back the way the
/// caller wrote it.
#[derive(Clone, Copy)]
enum OutputOrigin<'a> {
    /// `-o/--output`.
    Flag,
    /// The deprecated positional OUTPUT.
    Positional,
    /// The `output` key of a `--config` file at this path.
    Config(&'a Path),
}

impl OutputOrigin<'_> {
    /// `path` as the caller wrote it: `-o out.rez`, `OUTPUT out.rez`, or
    /// `in rec.toml: output = "out.rez"`.
    fn quote(self, path: &Path) -> String {
        match self {
            Self::Flag => format!("-o {}", path.display()),
            Self::Positional => format!("OUTPUT {}", path.display()),
            Self::Config(file) => format!(
                "in {}: output = {:?}",
                file.display(),
                path.display().to_string()
            ),
        }
    }
}

/// "A rezolus 5.x recorder (5.27.0 or later)", the fallback every refusal of
/// a removed 5.x behaviour names, at the start of a sentence.
fn recorder_5x() -> String {
    format!("A rezolus 5.x recorder ({} or later)", super::RELEASE_5X)
}

/// The refusal for a format 6.x no longer writes. `asked` is the flag or
/// path that named it, quoted back first.
fn removed_format(asked: &str, format: &str) -> String {
    let convert = if format == "rez" {
        " `rezolus recording upgrade --to dendro in.rez -o out.dendro` converts a .rez \
         afterwards."
    } else {
        ""
    };
    format!(
        "{asked}: rezolus 6.x writes .dendro only (-o out.dendro); .{format} output was \
         removed in 6.0. {} still writes .{format}.{convert}",
        recorder_5x()
    )
}

/// Accept `--format dendro` (or the TOML `format` key), and refuse every
/// other value: the 5.x formats by name, anything else as unknown.
fn check_format(format: &str) -> Result<(), String> {
    match format {
        "dendro" => Ok(()),
        f if REMOVED_FORMATS.contains(&f) => Err(removed_format(&format!("--format {f}"), f)),
        other => Err(format!(
            "unknown format {other:?}: rezolus 6.x writes .dendro only"
        )),
    }
}

/// Accept an output path ending in `.dendro`, and refuse any other, quoting
/// the path back as `origin` gave it.
///
/// An extension 5.x read as a format (`.rez`, `.parquet`, `.raw`) is refused
/// by name. Any other extension, or none, is refused too: 5.x wrote parquet
/// there, so a caller passing `-o capture.dat` expects parquet, and a
/// `.dendro` archive under that name would be a file whose name does not say
/// what it holds.
fn check_output(path: &Path, origin: OutputOrigin) -> Result<(), String> {
    let asked = origin.quote(path);
    match path.extension().and_then(|e| e.to_str()) {
        Some("dendro") => Ok(()),
        Some(ext) if REMOVED_FORMATS.contains(&ext) => Err(removed_format(&asked, ext)),
        _ => Err(format!(
            "{asked}: the output must end in .dendro; rezolus 6.x writes .dendro archives \
             only. {} wrote this path as parquet and still does.",
            recorder_5x()
        )),
    }
}

/// `--separate` (or `separate = true`) wrote one parquet or raw file per
/// endpoint. A `.dendro` holds each endpoint as its own recording, so the
/// flag has nothing left to do. It is refused rather than ignored: a caller
/// expecting one file per endpoint would otherwise find one archive.
fn refuse_separate() -> String {
    format!(
        "--separate: rezolus 6.x writes one .dendro holding each endpoint as its own \
         recording, and --separate was removed in 6.0. {} still writes one parquet or \
         raw file per endpoint.",
        recorder_5x()
    )
}

/// Resolve the recording URL from the `--url` flag and the deprecated
/// positional URL. Returns `(url, positional_was_used)`. Errors if both are
/// supplied.
fn resolve_url(flag: Option<&Url>, positional: Option<&Url>) -> Result<(Url, bool), String> {
    match (flag, positional) {
        (Some(_), Some(_)) => {
            Err("specify either --url or the positional URL, not both".to_string())
        }
        (Some(u), None) => Ok((u.clone(), false)),
        (None, Some(u)) => Ok((u.clone(), true)),
        (None, None) => Ok((Url::parse(DEFAULT_URL).unwrap(), false)),
    }
}

/// Resolve the output path from `-o/--output` and the deprecated positional
/// OUTPUT. Returns `(path, positional_was_used)`; `None` means neither was
/// given. Errors if both are supplied.
fn resolve_output(
    flag: Option<&Path>,
    positional: Option<&Path>,
) -> Result<(Option<PathBuf>, bool), String> {
    match (flag, positional) {
        (Some(_), Some(_)) => {
            Err("specify either -o/--output or the positional OUTPUT, not both".to_string())
        }
        (Some(p), None) => Ok((Some(p.to_path_buf()), false)),
        (None, Some(p)) => Ok((Some(p.to_path_buf()), true)),
        (None, None) => Ok((None, false)),
    }
}

impl RecordingConfig {
    /// The configuration `args` give, with every `source=` read as
    /// `alias=` ([`RecordingConfig::read_source_as_alias`]); a note says so
    /// for each.
    pub fn from_args(args: &ArgMatches) -> Result<Self, String> {
        let mut config = Self::from_args_as_given(args)?;
        for note in config.read_source_as_alias()? {
            eprintln!("{note}");
        }
        Ok(config)
    }

    /// `source=` is the deprecated spelling of `alias=`, the user's name for
    /// an endpoint: an endpoint's `source=` (from `--endpoint`, a config
    /// file, or `--metadata source=` with `--url`) becomes its `alias`, and
    /// every `--label source=` becomes `--label alias=`. A recording then
    /// carries a `source` label only when its producer declares one. Each
    /// endpoint's `source`, `alias`, `tier` and `service_kind` must be a value
    /// with no whitespace around it, from any of them. Returns a note per
    /// rewrite; refuses a `source=` and an `alias=` that disagree.
    fn read_source_as_alias(&mut self) -> Result<Vec<String>, String> {
        let mut notes = Vec::new();
        for ep in &mut self.endpoints {
            for (key, value) in [
                ("source", &ep.source),
                ("alias", &ep.alias),
                ("tier", &ep.tier),
                ("service_kind", &ep.service_kind),
            ] {
                if value
                    .as_deref()
                    .is_some_and(|v| v.is_empty() || v.trim() != v)
                {
                    let value = value.as_deref().unwrap_or_default();
                    return Err(format!(
                        "{}: {key}={value:?} needs a value with no whitespace around it",
                        ep.url
                    ));
                }
            }
            let Some(source) = ep.source.take() else {
                continue;
            };
            if let Some(alias) = ep.alias.as_ref().filter(|a| **a != source) {
                return Err(format!(
                    "{}: source={source} and alias={alias} name the endpoint differently; \
                     source= is the old spelling of alias=, so give alias= alone",
                    ep.url
                ));
            }
            notes.push(format!(
                "note: source={source} on {} is read as alias={source}; source= is \
                 deprecated, use alias=",
                ep.url
            ));
            ep.alias = Some(source);
        }
        let sources: Vec<String> = self
            .labels
            .iter()
            .filter(|(k, _)| k == "source")
            .map(|(_, v)| v.clone())
            .collect();
        if let Some(source) = sources.first().cloned() {
            if let Some(other) = sources.iter().find(|s| **s != source) {
                return Err(format!(
                    "--label source={source} and --label source={other} disagree; give one \
                     --label alias= in their place"
                ));
            }
            self.labels.retain(|(k, _)| k != "source");
            // The last `--label alias=` is the one a recording carries.
            match self.labels.iter().rev().find(|(k, _)| k == "alias") {
                Some((_, alias)) if *alias != source => {
                    return Err(format!(
                        "--label source={source} and --label alias={alias} disagree; \
                         source= is the old spelling of alias=, so give alias= alone"
                    ));
                }
                Some(_) => {}
                None => self.labels.push(("alias".to_string(), source.clone())),
            }
            notes.push(format!(
                "note: --label source={source} is read as --label alias={source}; source= \
                 is deprecated, use alias="
            ));
        }
        Ok(notes)
    }

    fn from_args_as_given(args: &ArgMatches) -> Result<Self, String> {
        let verbose = *args.get_one::<u8>("VERBOSE").unwrap_or(&0);
        let interval = *args
            .get_one::<humantime::Duration>("INTERVAL")
            .unwrap_or(&humantime::Duration::from_str("1s").unwrap());
        let duration = args.get_one::<humantime::Duration>("DURATION").copied();
        if let Some(format) = args.get_one::<String>("FORMAT") {
            check_format(format)?;
        }
        if args.get_flag("SEPARATE") {
            return Err(refuse_separate());
        }
        let record_command_line = args.get_flag("RECORD_COMMAND_LINE");
        let metadata: Vec<(String, String)> = args
            .get_many::<String>("METADATA")
            .unwrap_or_default()
            .filter_map(|s| {
                s.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect();
        // A recording keeps its producer epochs as entries in its recorder
        // layer; these keys belong to recordings written before
        // metriken-recorder 0.7, and the layer function refuses them in any
        // entry.
        if let Some((key, _)) = metadata.iter().find(|(k, _)| {
            k == crate::parquet_metadata::KEY_PRODUCER_EPOCH
                || k == crate::parquet_metadata::KEY_PRODUCER_EPOCHS
        }) {
            return Err(format!(
                "--metadata {key}=: a recording keeps its producer epochs as entries in its \
                 recorder layer, and {key} is reserved for recordings written before \
                 metriken-recorder 0.7, so it cannot be set; use another key"
            ));
        }
        let labels: Vec<(String, String)> = args
            .get_many::<String>("LABEL")
            .unwrap_or_default()
            .filter_map(|s| {
                s.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect();

        let command: Option<Vec<String>> = args
            .get_many::<String>("COMMAND")
            .map(|vals| vals.map(|s| s.to_string()).collect());

        // Resolve output once (used by every mode except --config, which
        // prefers its TOML output when -o is not given).
        let out_flag = args.get_one::<PathBuf>("OUTPUT_FLAG").map(|p| p.as_path());
        let out_pos = args.get_one::<PathBuf>("OUTPUT").map(|p| p.as_path());
        let (explicit_output, output_deprecated) = resolve_output(out_flag, out_pos)?;
        let explicit_origin = if output_deprecated {
            OutputOrigin::Positional
        } else {
            OutputOrigin::Flag
        };

        // Mode 1: --config file.toml
        //
        // Read alone, without the `<stem>.d/` drop-ins the agent, exporter
        // and hindsight read (crate::common::config_files): the packages
        // install no recorder config, so there is no package-owned file for
        // local settings to sit beside, and a file written for one run should
        // not pick up a directory that happens to sit next to it.
        if let Some(config_path) = args.get_one::<PathBuf>("CONFIG_FILE") {
            let contents = std::fs::read_to_string(config_path)
                .map_err(|e| format!("failed to read config file: {e}"))?;
            let toml_cfg: TomlConfig =
                toml::from_str(&contents).map_err(|e| format!("failed to parse config: {e}"))?;

            // CLI flags override TOML values
            let interval =
                if args.value_source("INTERVAL") == Some(clap::parser::ValueSource::CommandLine) {
                    interval
                } else if let Some(ref s) = toml_cfg.recording.interval {
                    humantime::Duration::from_str(s)
                        .map_err(|e| format!("invalid interval in config: {e}"))?
                } else {
                    interval
                };

            if let Some(ref format) = toml_cfg.recording.format {
                check_format(format).map_err(|e| format!("in {}: {e}", config_path.display()))?;
            }
            if toml_cfg.recording.separate == Some(true) {
                return Err(format!(
                    "in {}: {}",
                    config_path.display(),
                    refuse_separate()
                ));
            }

            if toml_cfg.endpoints.is_empty() {
                return Err("config file must define at least one endpoint".to_string());
            }
            if let Some(ep) = toml_cfg.endpoints.iter().find(|ep| {
                ep.arm
                    .as_deref()
                    .is_some_and(|a| a.is_empty() || a.trim() != a)
            }) {
                return Err(format!(
                    "in {}: endpoint {}: arm needs a value with no whitespace around it",
                    config_path.display(),
                    ep.url
                ));
            }

            let (output, origin) = match explicit_output {
                Some(p) => (p, explicit_origin),
                None => (
                    PathBuf::from(toml_cfg.recording.output),
                    OutputOrigin::Config(config_path),
                ),
            };
            check_output(&output, origin)?;
            let mut endpoints = toml_cfg.endpoints;
            // A relative `template` names a file beside the config file, as
            // the file's author sees it, not one in the working directory.
            let config_dir = config_path.parent().unwrap_or(Path::new(""));
            for ep in &mut endpoints {
                if let Some(t) = ep.template.as_mut().filter(|t| t.is_relative()) {
                    *t = config_dir.join(&*t);
                }
                ep.load_template()
                    .map_err(|e| format!("in {}: {e}", config_path.display()))?;
            }

            return Ok(RecordingConfig {
                interval,
                duration,
                verbose,
                output,
                metadata,
                labels,
                endpoints,
                command: command.clone(),
                record_command_line,
            });
        }

        let output = match explicit_output {
            Some(p) => {
                check_output(&p, explicit_origin)?;
                p
            }
            None => PathBuf::from(DEFAULT_OUTPUT),
        };

        // Mode 2: --endpoint url,source=name (repeatable)
        if let Some(endpoint_strs) = args.get_many::<String>("ENDPOINT") {
            let endpoints: Result<Vec<EndpointConfig>, String> =
                endpoint_strs.map(|s| parse_endpoint_str(s)).collect();
            let mut endpoints = endpoints?;
            for ep in &mut endpoints {
                ep.load_template()?;
            }

            if endpoints.is_empty() {
                return Err("at least one --endpoint is required".to_string());
            }

            return Ok(RecordingConfig {
                interval,
                duration,
                verbose,
                output,
                metadata,
                labels,
                endpoints,
                command: command.clone(),
                record_command_line,
            });
        }

        // Mode 3: --url / positional <URL>, single endpoint.
        let url_flag = args.get_one::<Url>("URL_FLAG");
        let url_pos = args.get_one::<Url>("URL");
        let (url, url_deprecated) = resolve_url(url_flag, url_pos)?;

        if url_deprecated {
            eprintln!("note: the positional URL is deprecated, use --url");
        }
        if output_deprecated {
            eprintln!("note: the positional OUTPUT is deprecated, use -o/--output");
        }

        // `--metadata source=` names the one endpoint: it is read as the
        // endpoint's `source=` (and so as `alias=`), not kept as metadata.
        let sources: Vec<&String> = metadata
            .iter()
            .filter(|(k, _)| k == "source")
            .map(|(_, v)| v)
            .collect();
        let source = sources.first().map(|s| (*s).clone());
        let first = sources.first().copied();
        if let Some((first, other)) =
            first.and_then(|f| sources.iter().find(|v| **v != f).map(|o| (f, o)))
        {
            return Err(format!(
                "--metadata source={first} and --metadata source={other} disagree; give one \
                 --metadata source=NAME, or --label alias=NAME, in their place"
            ));
        }
        let metadata: Vec<(String, String)> = metadata
            .into_iter()
            .filter(|(k, _)| k != "source")
            .collect();

        let endpoint = EndpointConfig {
            url,
            source,
            alias: None,
            tier: None,
            service_kind: None,
            role: None,
            protocol: None,
            template: None,
            template_override: false,
            template_json: None,
            arm: None,
            host: None,
            arg: None,
        };

        Ok(RecordingConfig {
            interval,
            duration,
            verbose,
            output,
            metadata,
            labels,
            endpoints: vec![endpoint],
            command,
            record_command_line,
        })
    }
}

/// Parse `"http://host:port/path,source=name,role=agent,host=web-01,protocol=prometheus,template=kpis.json"`.
/// URL is everything before the first comma. Key=value pairs after. The
/// template file is only named here; [`EndpointConfig::load_template`] reads
/// it.
pub fn parse_endpoint_str(s: &str) -> Result<EndpointConfig, String> {
    let (url_str, rest) = match s.find(',') {
        Some(idx) => (&s[..idx], Some(&s[idx + 1..])),
        None => (s, None),
    };

    let url = Url::parse(url_str).map_err(|e| format!("invalid URL '{url_str}': {e}"))?;

    let mut source: Option<String> = None;
    let mut role: Option<String> = None;
    let mut protocol: Option<Protocol> = None;
    let mut template: Option<PathBuf> = None;
    let mut template_override = false;
    let mut arm: Option<String> = None;
    let mut host: Option<String> = None;
    let mut alias: Option<String> = None;
    let mut tier: Option<String> = None;
    let mut service_kind: Option<String> = None;

    if let Some(opts) = rest {
        for pair in opts.split(',') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair
                .split_once('=')
                .ok_or_else(|| format!("expected key=value, got: '{pair}'"))?;
            match key {
                "source" => source = Some(value.to_string()),
                "role" => role = Some(value.to_string()),
                "template" => {
                    if value.is_empty() {
                        return Err("template= needs a file path".to_string());
                    }
                    template = Some(PathBuf::from(value));
                }
                "template_override" => {
                    template_override = match value {
                        "true" => true,
                        "false" => false,
                        other => {
                            return Err(format!(
                                "template_override={other:?} is not true or false"
                            ));
                        }
                    };
                }
                "arm" if value.is_empty() => return Err("arm= needs a value".to_string()),
                "arm" if value.trim() != value => {
                    return Err(format!("arm={value:?} has whitespace around it"));
                }
                "arm" => arm = Some(value.to_string()),
                "host" if value.is_empty() => return Err("host= needs a name".to_string()),
                "host" if value.trim() != value => {
                    return Err(format!("host={value:?} has whitespace around it"));
                }
                "host" => host = Some(value.to_string()),
                "alias" | "tier" | "service_kind" if value.is_empty() => {
                    return Err(format!("{key}= needs a value"));
                }
                "alias" | "tier" | "service_kind" if value.trim() != value => {
                    return Err(format!("{key}={value:?} has whitespace around it"));
                }
                "alias" => alias = Some(value.to_string()),
                "tier" => tier = Some(value.to_string()),
                "service_kind" => service_kind = Some(value.to_string()),
                "protocol" => {
                    protocol = Some(match value {
                        "stream" | "rezolus" | "msgpack" => Protocol::Stream,
                        "prometheus" => Protocol::Prometheus,
                        other => return Err(format!("unknown protocol: '{other}'")),
                    });
                }
                other => return Err(format!("unknown endpoint option: '{other}'")),
            }
        }
    }

    Ok(EndpointConfig {
        url,
        source,
        alias,
        tier,
        service_kind,
        role,
        protocol,
        template,
        template_override,
        template_json: None,
        arm,
        host,
        arg: Some(s.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::endpoint::Protocol;

    fn parse(args: &[&str]) -> Result<RecordingConfig, String> {
        let mut argv = vec!["record"];
        argv.extend_from_slice(args);
        crate::recorder::command()
            .try_get_matches_from(argv)
            .map_err(|e| e.to_string())
            .and_then(|m| RecordingConfig::from_args(&m))
    }

    #[test]
    fn label_flag_parses_into_config() {
        let cfg = parse(&[
            "--url",
            "http://localhost:4241",
            "--label",
            "arm=redis",
            "--label",
            "role=server",
        ])
        .unwrap();
        assert_eq!(
            cfg.labels,
            vec![
                ("arm".to_string(), "redis".to_string()),
                ("role".to_string(), "server".to_string()),
            ]
        );
    }

    /// A bare `rezolus record` writes `rezolus.dendro`.
    #[test]
    fn no_output_defaults_to_rezolus_dendro() {
        assert_eq!(parse(&[]).unwrap().output, PathBuf::from("rezolus.dendro"));
        assert_eq!(
            parse(&["-o", "out.dendro"]).unwrap().output,
            PathBuf::from("out.dendro")
        );
    }

    /// Each extension 5.x read as a format is refused by name, pointing at
    /// `.dendro` and at a 5.x recorder, and quoting the path the way it was
    /// given: `-o out.rez`, or `OUTPUT out.rez` for the positional form.
    #[test]
    fn an_output_in_a_removed_format_is_refused() {
        for ext in ["rez", "parquet", "raw"] {
            let path = format!("out.{ext}");
            // `-o`, and the deprecated positional OUTPUT after a positional URL.
            for (args, asked) in [
                (vec!["-o", path.as_str()], format!("-o {path}: ")),
                (vec!["http://h:1", &path], format!("OUTPUT {path}: ")),
            ] {
                let err = parse(&args).err().unwrap_or_else(|| panic!("{args:?}"));
                assert!(err.starts_with(&asked), "{asked:?} starts {err}");
                for needle in [
                    "writes .dendro only",
                    "-o out.dendro",
                    &format!("5.x recorder ({} or later)", crate::recorder::RELEASE_5X),
                ] {
                    assert!(err.contains(needle), "{needle:?} in {err}");
                }
                assert_eq!(err.contains("upgrade --to dendro"), ext == "rez", "{err}");
            }
        }
    }

    /// Any other extension, or none, is refused too, pointing at the 5.x
    /// recorder that wrote parquet there.
    #[test]
    fn an_output_not_ending_in_dendro_is_refused() {
        for path in ["capture.dat", "capture", "out.dendro.tmp"] {
            let err = parse(&["-o", path])
                .err()
                .unwrap_or_else(|| panic!("{path}"));
            assert!(err.starts_with(&format!("-o {path}: ")), "{err}");
            assert!(err.contains("must end in .dendro"), "{err}");
            assert!(err.contains("5.x recorder"), "{err}");
            assert!(err.contains("as parquet"), "{err}");
        }
    }

    /// `--format dendro` is still accepted; the removed formats are refused
    /// by name and anything else as unknown.
    #[test]
    fn format_accepts_only_dendro() {
        assert!(parse(&["--format", "dendro"]).is_ok());
        assert!(parse(&["-f", "dendro", "-o", "x.dendro"]).is_ok());
        for f in ["rez", "parquet", "raw"] {
            let err = parse(&["--format", f]).err().unwrap();
            assert!(err.contains(&format!("--format {f}")), "{err}");
            assert!(err.contains("writes .dendro only"), "{err}");
            assert!(err.contains("5.x recorder"), "{err}");
        }
        let err = parse(&["--format", "csv"]).err().unwrap();
        assert!(err.contains("unknown format"), "{err}");
    }

    /// `--separate` is refused with any number of endpoints, rather than
    /// ignored.
    #[test]
    fn separate_is_refused() {
        for args in [
            &["--separate"][..],
            &[
                "--separate",
                "--endpoint",
                "http://a:1",
                "--endpoint",
                "http://b:1",
            ],
        ] {
            let err = parse(args).err().unwrap();
            assert!(err.contains("--separate"), "{err}");
            assert!(err.contains("5.x recorder"), "{err}");
        }
    }

    /// A config file's `[[endpoints]]` entry takes `arm`, and refuses an
    /// empty one as `--endpoint url,arm=` does.
    #[test]
    fn a_config_endpoint_takes_an_arm() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, arm: &str| {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                format!(
                    "[recording]\noutput = \"run.dendro\"\n\n[[endpoints]]\n\
                     url = \"http://localhost:4241\"\narm = \"{arm}\"\n"
                ),
            )
            .unwrap();
            path.to_str().unwrap().to_string()
        };
        let cfg = parse(&["--config", &write("ok.toml", "baseline")]).unwrap();
        assert_eq!(cfg.endpoints[0].arm.as_deref(), Some("baseline"));
        let err = parse(&["--config", &write("empty.toml", "")])
            .err()
            .unwrap();
        assert!(err.contains("arm needs a value"), "{err}");
        let err = parse(&["--config", &write("spaced.toml", " baseline")])
            .err()
            .unwrap();
        assert!(err.contains("whitespace"), "{err}");
    }

    /// A config file is held to the same rules: its output must be a
    /// `.dendro`, its `format` must be `dendro`, and `separate = true` is
    /// refused. `-o` on the command line overrides its output.
    #[test]
    fn a_config_file_is_held_to_the_same_rules() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, recording: &str| {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                format!(
                    "[recording]\n{recording}\n\n[[endpoints]]\nurl = \"http://localhost:4241\"\n"
                ),
            )
            .unwrap();
            path.to_str().unwrap().to_string()
        };

        let ok = write("ok.toml", "output = \"run.dendro\"\nformat = \"dendro\"");
        let cfg = parse(&["--config", &ok]).unwrap();
        assert_eq!(cfg.output, PathBuf::from("run.dendro"));

        let parquet = write("parquet.toml", "output = \"run.parquet\"");
        let err = parse(&["--config", &parquet]).err().unwrap();
        assert!(
            err.starts_with(&format!("in {parquet}: output = \"run.parquet\": ")),
            "{err}"
        );
        assert!(err.contains("5.x recorder"), "{err}");
        let dat = write("dat.toml", "output = \"run.dat\"");
        let err = parse(&["--config", &dat]).err().unwrap();
        assert!(
            err.starts_with(&format!("in {dat}: output = \"run.dat\": ")),
            "{err}"
        );
        assert_eq!(
            parse(&["--config", &parquet, "-o", "run.dendro"])
                .unwrap()
                .output,
            PathBuf::from("run.dendro")
        );

        let rez = write("rez.toml", "output = \"run.dendro\"\nformat = \"rez\"");
        let err = parse(&["--config", &rez]).err().unwrap();
        assert!(err.contains("--format rez"), "{err}");

        let separate = write("separate.toml", "output = \"run.dendro\"\nseparate = true");
        let err = parse(&["--config", &separate]).err().unwrap();
        assert!(err.contains("--separate"), "{err}");
        let not_separate = write("not.toml", "output = \"run.dendro\"\nseparate = false");
        assert!(parse(&["--config", &not_separate]).is_ok());
    }

    /// `--stream` was removed before 6.0.0: the output format decides the
    /// transport. A script still passing it fails as clap fails on any
    /// unknown argument, rather than having it silently ignored.
    #[test]
    fn stream_is_rejected_as_an_unknown_argument() {
        let err = crate::recorder::command()
            .try_get_matches_from(["record", "--stream"])
            .expect_err("--stream is not an argument");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
        assert_eq!(err.exit_code(), 2);
        let help = crate::recorder::command().render_long_help().to_string();
        assert!(!help.contains("--stream"), "{help}");
    }

    /// `--rez-version` is gone, and a script still passing it must FAIL rather
    /// than be silently ignored.
    #[test]
    fn rez_version_is_rejected() {
        let parse = |args: &[&str]| crate::recorder::command().try_get_matches_from(args);

        // The recorder still works without it.
        assert!(parse(&["record", "--url", "http://localhost:4241"]).is_ok());

        for v in ["2", "3"] {
            assert!(
                parse(&[
                    "record",
                    "--url",
                    "http://localhost:4241",
                    "--rez-version",
                    v
                ])
                .is_err(),
                "--rez-version {v} must be rejected outright, not accepted and ignored"
            );
        }
    }

    /// `--node` / `--instance` are gone, and a script still passing them must
    /// FAIL rather than be silently ignored.
    ///
    /// They were added by #795 ("labeling at capture time") but no reader was
    /// ever written for either. The keys they were meant to set are plain file
    /// metadata (`node`, `instance`, the same ones `recording combine` reads),
    /// so `--metadata node=web-01` was always the working form.
    #[test]
    fn node_and_instance_are_rejected_now_that_the_dead_flags_are_gone() {
        let parse = |args: &[&str]| crate::recorder::command().try_get_matches_from(args);

        assert!(parse(&["record", "--url", "http://localhost:4241"]).is_ok());

        for flag in ["--node", "--instance"] {
            assert!(
                parse(&["record", "--url", "http://localhost:4241", flag, "web-01"]).is_err(),
                "{flag} must be rejected outright, not accepted and ignored"
            );
        }

        // The replacement still works and lands as a metadata pair.
        let matches = parse(&[
            "record",
            "--url",
            "http://localhost:4241",
            "--metadata",
            "node=web-01",
        ])
        .unwrap();
        let cfg = RecordingConfig::from_args(&matches).unwrap();
        assert_eq!(
            cfg.metadata,
            vec![("node".to_string(), "web-01".to_string())]
        );
    }

    /// `producer_epoch` and `producer_epochs` are reserved for recordings
    /// written before metriken-recorder 0.7: setting either with `--metadata`
    /// is refused.
    #[test]
    fn metadata_naming_the_producer_epoch_is_refused() {
        for key in ["producer_epoch", "producer_epochs"] {
            let arg = format!("{key}=mine");
            let err = parse(&["--url", "http://localhost:4241", "--metadata", &arg])
                .err()
                .unwrap_or_else(|| panic!("--metadata {arg} must be refused"));
            assert!(
                err.contains("reserved for recordings written before"),
                "{err}"
            );
        }
        assert!(parse(&["--url", "http://localhost:4241", "--metadata", "epoch=x"]).is_ok());
    }

    #[test]
    fn resolve_url_defaults_to_localhost() {
        let (url, deprecated) = resolve_url(None, None).unwrap();
        assert_eq!(url.as_str(), "http://localhost:4241/");
        assert!(!deprecated);
    }

    #[test]
    fn resolve_url_flag_wins() {
        let flag = Url::parse("http://example:9090").unwrap();
        let (url, deprecated) = resolve_url(Some(&flag), None).unwrap();
        assert_eq!(url.as_str(), "http://example:9090/");
        assert!(!deprecated);
    }

    #[test]
    fn resolve_url_positional_is_deprecated() {
        let pos = Url::parse("http://host:4241").unwrap();
        let (url, deprecated) = resolve_url(None, Some(&pos)).unwrap();
        assert_eq!(url.as_str(), "http://host:4241/");
        assert!(deprecated);
    }

    #[test]
    fn resolve_url_both_is_error() {
        let a = Url::parse("http://a:1").unwrap();
        let b = Url::parse("http://b:2").unwrap();
        assert!(resolve_url(Some(&a), Some(&b)).is_err());
    }

    #[test]
    fn resolve_output_none_when_neither_is_given() {
        let (out, dep) = resolve_output(None, None).unwrap();
        assert_eq!(out, None);
        assert!(!dep);
    }

    #[test]
    fn resolve_output_positional_is_deprecated() {
        let pos = PathBuf::from("legacy.dendro");
        let (out, dep) = resolve_output(None, Some(&pos)).unwrap();
        assert_eq!(out, Some(pos));
        assert!(dep);
    }

    #[test]
    fn resolve_output_both_is_error() {
        let flag = PathBuf::from("new.dendro");
        let pos = PathBuf::from("legacy.dendro");
        assert!(resolve_output(Some(&flag), Some(&pos)).is_err());
    }

    #[test]
    fn test_parse_endpoint_str_full() {
        let ep = parse_endpoint_str("http://localhost:4241,source=rezolus,role=agent").unwrap();
        assert_eq!(ep.source.as_deref(), Some("rezolus"));
        assert_eq!(ep.role.as_deref(), Some("agent"));
    }

    /// `alias=`, `tier=` and `service_kind=` are endpoint options, each a
    /// value without surrounding whitespace.
    #[test]
    fn an_endpoint_takes_alias_tier_and_service_kind() {
        let ep =
            parse_endpoint_str("http://a:8000/metrics,alias=p0,tier=server,service_kind=prefill")
                .unwrap();
        assert_eq!(ep.alias.as_deref(), Some("p0"));
        assert_eq!(ep.tier.as_deref(), Some("server"));
        assert_eq!(ep.service_kind.as_deref(), Some("prefill"));
        for bad in ["alias=", "tier= x", "service_kind= x"] {
            let arg = format!("http://a:8000/metrics,{bad}");
            assert!(parse_endpoint_str(&arg).is_err(), "{arg}");
        }
    }

    /// `source=` is read as `alias=` on every way of giving an endpoint, and
    /// a run-wide `--label source=` as `--label alias=`; a `source=` and an
    /// `alias=` that disagree are refused.
    #[test]
    fn source_is_read_as_alias() {
        let cfg = parse(&["--endpoint", "http://a:4241,source=web"]).unwrap();
        assert_eq!(cfg.endpoints[0].alias.as_deref(), Some("web"));
        assert_eq!(cfg.endpoints[0].source, None);
        let cfg = parse(&["--endpoint", "http://a:4241,source=web,alias=web"]).unwrap();
        assert_eq!(cfg.endpoints[0].alias.as_deref(), Some("web"));
        let err = parse(&["--endpoint", "http://a:4241,source=web,alias=db"])
            .err()
            .expect("refused");
        assert!(err.contains("source=web and alias=db"), "{err}");

        let cfg = parse(&["--url", "http://a:4241", "--metadata", "source=web"]).unwrap();
        assert_eq!(cfg.endpoints[0].alias.as_deref(), Some("web"));
        assert!(
            !cfg.metadata.iter().any(|(k, _)| k == "source"),
            "{:?}",
            cfg.metadata
        );

        let cfg = parse(&["--url", "http://a:4241", "--label", "source=run"]).unwrap();
        assert_eq!(cfg.labels, [("alias".to_string(), "run".to_string())]);
        let err = parse(&[
            "--url",
            "http://a:4241",
            "--label",
            "source=run",
            "--label",
            "alias=other",
        ])
        .err()
        .expect("refused");
        assert!(err.contains("disagree"), "{err}");

        // Every `--label source=` is read as an alias, and two that differ
        // are refused; the last `--label alias=` is the one compared.
        let cfg = parse(&[
            "--url",
            "http://a:4241",
            "--label",
            "source=run",
            "--label",
            "source=run",
        ])
        .unwrap();
        assert_eq!(cfg.labels, [("alias".to_string(), "run".to_string())]);
        let err = parse(&[
            "--url",
            "http://a:4241",
            "--label",
            "source=a",
            "--label",
            "source=b",
        ])
        .err()
        .expect("refused");
        assert!(err.contains("source=a and --label source=b"), "{err}");
        let cfg = parse(&[
            "--url",
            "http://a:4241",
            "--label",
            "alias=a",
            "--label",
            "alias=b",
            "--label",
            "source=b",
        ])
        .unwrap();
        assert!(
            !cfg.labels.iter().any(|(k, _)| k == "source"),
            "{:?}",
            cfg.labels
        );

        // A config file's endpoint is checked the same way.
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("record.toml");
        std::fs::write(
            &toml,
            "[recording]\noutput = \"out.dendro\"\n\n[[endpoints]]\nurl = \"http://a:4241\"\nalias = \" padded\"\n",
        )
        .unwrap();
        let err = parse(&["--config", toml.to_str().unwrap()])
            .err()
            .expect("refused");
        assert!(err.contains("alias=\" padded\""), "{err}");

        // Two `--metadata source=` with `--url` that differ are refused.
        let err = parse(&[
            "--url",
            "http://a:4241",
            "--metadata",
            "source=a",
            "--metadata",
            "source=b",
        ])
        .err()
        .expect("refused");
        assert!(
            err.contains("--metadata source=a and --metadata source=b"),
            "{err}"
        );

        // An empty or padded `source=` is refused, as `alias=` is.
        for bad in ["source=", "source= web"] {
            let arg = format!("http://a:4241,{bad}");
            assert!(parse(&["--endpoint", &arg]).is_err(), "{arg}");
        }
    }

    #[test]
    fn test_parse_endpoint_str_url_only() {
        let ep = parse_endpoint_str("http://localhost:9090/metrics").unwrap();
        assert!(ep.source.is_none()); // the recording has none unless its producer gives one
        assert!(ep.role.is_none());
    }

    #[test]
    fn test_parse_endpoint_str_with_protocol() {
        let ep =
            parse_endpoint_str("http://host:9090/metrics,source=vllm,protocol=prometheus").unwrap();
        assert_eq!(ep.protocol, Some(Protocol::Prometheus));
    }

    /// `protocol=stream` records the endpoint from its stream only;
    /// `rezolus` and `msgpack` (the 5.x spelling, which named an agent)
    /// mean the same, on the command line and in a config file.
    #[test]
    fn protocol_stream_rezolus_and_msgpack_all_mean_stream() {
        for p in ["stream", "rezolus", "msgpack"] {
            let ep = parse_endpoint_str(&format!("http://host:4241,protocol={p}")).unwrap();
            assert_eq!(ep.protocol, Some(Protocol::Stream), "{p}");
            let ep: EndpointConfig =
                toml::from_str(&format!("url = \"http://host:4241\"\nprotocol = \"{p}\"\n"))
                    .unwrap();
            assert_eq!(ep.protocol, Some(Protocol::Stream), "{p}");
        }
        assert!(parse_endpoint_str("http://host:4241,protocol=binary").is_err());
    }

    /// `template=` names a file and reads nothing; the file is read by
    /// `from_args`, from `--endpoint` and from a config file's
    /// `[[endpoints]]` alike, and a bad one refuses the configuration.
    #[test]
    fn an_endpoint_template_is_read_and_checked_from_either_form() {
        let ep =
            parse_endpoint_str("http://host:9090/metrics,source=vllm,template=kpis.json").unwrap();
        assert_eq!(ep.template, Some(PathBuf::from("kpis.json")));
        assert_eq!(ep.template_json, None);
        assert!(parse_endpoint_str("http://host:9090/metrics,template=").is_err());

        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.json");
        let json = r#"{"service_name":"vllm","kpis":[{"role":"r","title":"t","query":"q","type":"gauge","unit_system":"count"}]}"#;
        std::fs::write(&good, json).unwrap();
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, json.replace("count", "widgets")).unwrap();
        let parse = |args: &[&str]| {
            let mut argv = vec!["record"];
            argv.extend_from_slice(args);
            crate::recorder::command()
                .try_get_matches_from(argv)
                .map_err(|e| e.to_string())
                .and_then(|m| RecordingConfig::from_args(&m))
        };
        let endpoint = |file: &Path| format!("http://h:9090/metrics,template={}", file.display());

        let cfg = parse(&["--endpoint", &endpoint(&good)]).unwrap();
        assert_eq!(cfg.endpoints[0].template_json.as_deref(), Some(json));
        let err = parse(&["--endpoint", &endpoint(&bad)]).err().unwrap();
        assert!(err.contains("unknown unit_system \"widgets\""), "{err}");
        assert!(err.contains("bad.json"), "{err}");

        let toml = |name: &str, file: &Path| {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                format!(
                    "[recording]\noutput = \"run.dendro\"\n\n[[endpoints]]\n\
                     url = \"http://h:9090/metrics\"\ntemplate = {:?}\n",
                    file.display().to_string()
                ),
            )
            .unwrap();
            path.to_str().unwrap().to_string()
        };
        let cfg = parse(&["--config", &toml("good.toml", &good)]).unwrap();
        assert_eq!(cfg.endpoints[0].template_json.as_deref(), Some(json));
        let bad_toml = toml("bad.toml", &bad);
        let err = parse(&["--config", &bad_toml]).err().unwrap();
        assert!(err.starts_with(&format!("in {bad_toml}: ")), "{err}");
        assert!(err.contains("unknown unit_system"), "{err}");

        // A relative path in a config file names a file beside it; the test
        // runs from the crate root, where there is no good.json. On
        // --endpoint the same relative path is read from the working
        // directory, and is not found.
        let cfg = parse(&["--config", &toml("relative.toml", Path::new("good.json"))]).unwrap();
        assert_eq!(
            cfg.endpoints[0].template,
            Some(dir.path().join("good.json"))
        );
        assert_eq!(cfg.endpoints[0].template_json.as_deref(), Some(json));
        let err = parse(&["--endpoint", "http://h:9090/metrics,template=good.json"])
            .err()
            .unwrap();
        assert!(err.contains("failed to read good.json"), "{err}");
    }

    /// `template_override=` takes `true` or `false`, from `--endpoint` and as
    /// a config file's `template_override = true`, and is refused without
    /// `template=`.
    #[test]
    fn template_override_needs_a_template_and_a_boolean() {
        let ep = parse_endpoint_str("http://h:9090/metrics,template=k.json,template_override=true")
            .unwrap();
        assert!(ep.template_override);
        let ep =
            parse_endpoint_str("http://h:9090/metrics,template=k.json,template_override=false")
                .unwrap();
        assert!(!ep.template_override);
        let err = parse_endpoint_str("http://h:9090/metrics,template=k.json,template_override=yes")
            .unwrap_err();
        assert_eq!(err, r#"template_override="yes" is not true or false"#);

        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.json");
        std::fs::write(&good, r#"{"service_name":"vllm","kpis":[]}"#).unwrap();
        let parse = |args: &[&str]| {
            let mut argv = vec!["record"];
            argv.extend_from_slice(args);
            crate::recorder::command()
                .try_get_matches_from(argv)
                .map_err(|e| e.to_string())
                .and_then(|m| RecordingConfig::from_args(&m))
        };
        let err = parse(&["--endpoint", "http://h:9090/metrics,template_override=true"])
            .err()
            .unwrap();
        assert_eq!(
            err,
            "endpoint http://h:9090/metrics: template_override=true needs template=FILE"
        );
        let toml = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                format!(
                    "[recording]\noutput = \"run.dendro\"\n\n[[endpoints]]\n\
                     url = \"http://h:9090/metrics\"\n{body}"
                ),
            )
            .unwrap();
            path.to_str().unwrap().to_string()
        };
        let with = toml(
            "with.toml",
            &format!(
                "template = {:?}\ntemplate_override = true\n",
                good.display().to_string()
            ),
        );
        assert!(parse(&["--config", &with]).unwrap().endpoints[0].template_override);
        let without = toml("without.toml", "template_override = true\n");
        let err = parse(&["--config", &without]).err().unwrap();
        assert!(
            err.ends_with("template_override=true needs template=FILE"),
            "{err}"
        );
    }

    #[test]
    fn test_parse_endpoint_str_invalid_url() {
        let result = parse_endpoint_str("not-a-url,source=test");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_endpoint_str_unknown_option() {
        let result = parse_endpoint_str("http://host:80,source=x,foo=bar");
        assert!(result.is_err());
    }
}
