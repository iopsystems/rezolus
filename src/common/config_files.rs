//! Reading a mode's config file together with its drop-in directory.
//!
//! For a config file `<dir>/<stem>.toml`, the files `<dir>/<stem>.d/*.toml`
//! are read after it, in byte-wise lexical order of file name, and merged
//! over it at the `toml::Value` level before the result is deserialized:
//! tables merge recursively, and a later file's scalars and arrays (including
//! arrays of tables) replace the earlier value whole. Hidden files and files
//! not ending in `.toml` are skipped, and a missing directory is the same as
//! an empty one.
//!
//! The packages install a config at `/etc/rezolus/<mode>.toml` that sets
//! nothing and create an empty `/etc/rezolus/<mode>.d/`, so local settings
//! go in a file the package does not own and an upgrade never prompts over.
//! `rezolus record --config` does not read drop-ins (see
//! `src/recorder/config.rs`).

use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// A config deserialized from its main file and drop-ins, with the files read
/// in the order they were applied.
pub struct Loaded<T> {
    pub config: T,
    pub files: Vec<PathBuf>,
}

/// The drop-in directory of a config file: `<dir>/<stem>.d`.
pub fn dropin_dir(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default();
    let mut name = stem.to_os_string();
    name.push(".d");
    path.with_file_name(name)
}

/// The drop-in files of a config file, in the order they apply. A missing
/// directory has none; any other error reading it is returned.
pub fn dropin_files(path: &Path) -> Result<Vec<PathBuf>, String> {
    let dir = dropin_dir(path);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("unable to read {}: {e}", dir.display())),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("unable to read {}: {e}", dir.display()))?;
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if bytes.starts_with(b".") || !bytes.ends_with(b".toml") {
            continue;
        }
        let file = entry.path();
        // Follows symlinks, so a link to a file is read and a directory
        // named `x.toml` is not. A link whose target cannot be read (missing,
        // or on a filesystem not mounted yet) is an error, so the settings in
        // it are not dropped without a message.
        match std::fs::metadata(&file) {
            Ok(meta) if meta.is_file() => files.push(file),
            Ok(_) => {}
            Err(e) => {
                return Err(match std::fs::read_link(&file) {
                    Ok(target) => format!(
                        "unable to read {} (a symlink to {}): {e}",
                        file.display(),
                        target.display()
                    ),
                    Err(_) => format!("unable to read {}: {e}", file.display()),
                })
            }
        }
    }
    files.sort_by(|a, b| {
        let a = a.file_name().unwrap_or_default().as_encoded_bytes();
        let b = b.file_name().unwrap_or_default().as_encoded_bytes();
        a.cmp(b)
    });
    Ok(files)
}

/// Merge `overlay` into `base`: a table present in both merges recursively,
/// and any other value in `overlay` replaces the one in `base`.
pub fn merge(base: &mut Table, overlay: Table) {
    for (key, value) in overlay {
        if let Value::Table(overlay_table) = value {
            if let Some(Value::Table(base_table)) = base.get_mut(&key) {
                merge(base_table, overlay_table);
            } else {
                base.insert(key, Value::Table(overlay_table));
            }
        } else {
            base.insert(key, value);
        }
    }
}

fn read_table(path: &Path) -> Result<Table, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("unable to open config file {}: {e}", path.display()))?;
    content
        .parse::<Table>()
        .map_err(|e| format!("failed to parse config file {}: {e}", path.display()))
}

/// Read `path` and its drop-ins and merge them, returning the merged table
/// and the files read, in the order applied.
pub fn load_table(path: &Path) -> Result<(Table, Vec<PathBuf>), String> {
    let mut table = read_table(path)?;
    let mut files = vec![path.to_path_buf()];
    for file in dropin_files(path)? {
        merge(&mut table, read_table(&file)?);
        files.push(file);
    }
    Ok((table, files))
}

/// Deserialize a table `load_table` merged from `files`.
///
/// A deserialized `toml::Value` carries no source positions. With one file,
/// an error is reported from deserializing that file's text, with its line
/// and column. With drop-ins, the error names the key (``in `general.ttl` ``)
/// and lists the files read: a file can fail alone for a reason the merge
/// resolves (`niceness` in one file, `policy = "normal"` in another), so no
/// single file is blamed.
pub fn deserialize<T: DeserializeOwned>(table: Table, files: &[PathBuf]) -> Result<T, String> {
    Value::Table(table).try_into::<T>().map_err(|merged| {
        if let [file] = files {
            if let Ok(content) = std::fs::read_to_string(file) {
                if let Err(e) = toml::from_str::<T>(&content) {
                    return format!("invalid config in {}: {e}", file.display());
                }
            }
        }
        format!("invalid config merged from {}: {merged}", describe(files))
    })
}

/// Read `path` and its drop-ins, merge them, and deserialize the result.
pub fn load<T: DeserializeOwned>(path: &Path) -> Result<Loaded<T>, String> {
    let (table, files) = load_table(path)?;
    let config = deserialize(table, &files)?;
    Ok(Loaded { config, files })
}

/// The files read, in order, for a log line.
pub fn describe(files: &[PathBuf]) -> String {
    files
        .iter()
        .map(|f| f.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
pub mod test_support {
    use std::path::{Path, PathBuf};

    /// A temporary directory holding a main config file and, optionally, its
    /// drop-ins.
    pub struct ConfigDir {
        pub dir: tempfile::TempDir,
        pub main: PathBuf,
    }

    impl ConfigDir {
        pub fn new(stem: &str, main: &str) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let main_path = dir.path().join(format!("{stem}.toml"));
            std::fs::write(&main_path, main).expect("write main");
            Self {
                dir,
                main: main_path,
            }
        }

        pub fn dropin(&self, name: &str, content: &str) -> PathBuf {
            let d = super::dropin_dir(&self.main);
            std::fs::create_dir_all(&d).expect("mkdir");
            let p = d.join(name);
            std::fs::write(&p, content).expect("write dropin");
            p
        }

        pub fn path(&self) -> &Path {
            &self.main
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::ConfigDir;
    use super::*;

    fn table(s: &str) -> Table {
        s.parse().unwrap()
    }

    #[test]
    fn dropin_dir_is_beside_the_file_named_by_its_stem() {
        assert_eq!(
            dropin_dir(Path::new("/etc/rezolus/agent.toml")),
            PathBuf::from("/etc/rezolus/agent.d")
        );
        assert_eq!(
            dropin_dir(Path::new("agent.toml")),
            PathBuf::from("agent.d")
        );
    }

    #[test]
    fn a_later_scalar_replaces_and_tables_merge() {
        let mut base = table("a = 1\n[t]\nx = 1\ny = 1\n[t.u]\nz = 1\n");
        merge(&mut base, table("a = 2\n[t]\ny = 2\n[t.u]\nw = 2\n"));
        assert_eq!(
            base,
            table("a = 2\n[t]\nx = 1\ny = 2\n[t.u]\nz = 1\nw = 2\n")
        );
    }

    #[test]
    fn an_array_is_replaced_not_concatenated() {
        let mut base = table("a = [1, 2]\n[[e]]\nk = 1\n[[e]]\nk = 2\n");
        merge(&mut base, table("a = [3]\n[[e]]\nk = 3\n"));
        assert_eq!(base, table("a = [3]\n[[e]]\nk = 3\n"));
    }

    #[test]
    fn a_value_of_another_type_replaces_a_table_and_the_reverse() {
        let mut base = table("[t]\nx = 1\ns = 1\n");
        merge(&mut base, table("t = 5\n[s]\ny = 1\n"));
        assert_eq!(base, table("t = 5\n[s]\ny = 1\n"));
    }

    #[test]
    fn dropins_are_listed_in_byte_order_skipping_hidden_and_other_files() {
        let c = ConfigDir::new("agent", "");
        let b = c.dropin("b.toml", "");
        let upper = c.dropin("Z.toml", "");
        let a = c.dropin("10-a.toml", "");
        c.dropin(".hidden.toml", "");
        c.dropin("notes.txt", "");
        c.dropin("b.toml.bak", "");
        c.dropin("b.toml~", "");
        std::fs::create_dir(dropin_dir(c.path()).join("dir.toml")).unwrap();
        // '1' < 'Z' < 'b' bytewise.
        assert_eq!(dropin_files(c.path()).unwrap(), vec![a, upper, b]);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_dropin_is_read_and_a_dangling_one_is_an_error() {
        let c = ConfigDir::new("agent", "a = 1\n");
        let target = c.dropin(".target", "a = 2\n");
        let link = dropin_dir(c.path()).join("10-link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(dropin_files(c.path()).unwrap(), vec![link.clone()]);
        let loaded: Loaded<Table> = load(c.path()).unwrap();
        assert_eq!(loaded.config, table("a = 2\n"));

        let dangling = dropin_dir(c.path()).join("20-dangling.toml");
        std::os::unix::fs::symlink(dropin_dir(c.path()).join("missing"), &dangling).unwrap();
        let err = dropin_files(c.path()).unwrap_err();
        assert!(
            err.contains(&dangling.display().to_string()) && err.contains("a symlink to"),
            "error names the link and says it is one: {err}"
        );
    }

    #[test]
    fn a_missing_dropin_directory_is_no_dropins() {
        let c = ConfigDir::new("agent", "a = 1\n");
        assert!(dropin_files(c.path()).unwrap().is_empty());
        let loaded: Loaded<Table> = load(c.path()).unwrap();
        assert_eq!(loaded.files, vec![c.path().to_path_buf()]);
        assert_eq!(loaded.config, table("a = 1\n"));
    }

    #[test]
    fn load_applies_dropins_in_order_and_lists_the_files() {
        let c = ConfigDir::new("agent", "a = 1\nb = 1\n");
        let second = c.dropin("20.toml", "a = 3\n");
        let first = c.dropin("10.toml", "a = 2\nb = 2\n");
        let loaded: Loaded<Table> = load(c.path()).unwrap();
        assert_eq!(loaded.config, table("a = 3\nb = 2\n"));
        assert_eq!(loaded.files, vec![c.path().to_path_buf(), first, second]);
    }

    #[derive(serde::Deserialize, Debug)]
    #[allow(dead_code)]
    struct Typed {
        n: Option<u64>,
    }

    #[test]
    fn a_type_error_in_one_file_names_its_line() {
        let c = ConfigDir::new("agent", "\nn = \"x\"\n");
        let err = load::<Typed>(c.path()).err().expect("type error");
        assert!(err.contains(&c.path().display().to_string()), "{err}");
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn a_type_error_with_dropins_names_the_key_and_the_files() {
        let c = ConfigDir::new("agent", "n = 1\n");
        let bad = c.dropin("50-bad.toml", "n = \"x\"\n");
        let err = load::<Typed>(c.path()).err().expect("type error");
        assert!(err.contains(&bad.display().to_string()), "{err}");
        assert!(err.contains("`n`"), "{err}");
    }

    #[test]
    fn a_parse_error_names_the_dropin() {
        let c = ConfigDir::new("agent", "a = 1\n");
        let bad = c.dropin("50-bad.toml", "a = \n");
        let err = load::<Table>(c.path()).err().expect("parse error");
        assert!(err.contains(&bad.display().to_string()), "{err}");
    }
}
