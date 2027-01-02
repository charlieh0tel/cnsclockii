//! The antennas, each with its position and cable delay: a private file of
//! their own, for any tool that sets a GPS receiver to read, kept outside
//! every repository (`~/.config/gps/antennas.toml`).

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use gps_types::units::Nanoseconds;
use serde::{Deserialize, Serialize};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use crate::config::config_home;
use crate::geo::Geodetic;
use crate::m12::Position;

/// A new file's mode: it holds positions, so only its owner reads it.
const OWNER_ONLY: u32 = 0o600;

/// The antennas file, as written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Antennas {
    /// `[[antenna]]` each, named by a `[[clock]]` or `--antenna`.
    #[serde(default, rename = "antenna")]
    antennas: Vec<Antenna>,
}

/// One antenna: its position and the delay of its cable to the receiver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Antenna {
    pub(crate) name: String,
    pub(crate) latitude_deg: f64,
    pub(crate) longitude_deg: f64,
    pub(crate) ellipsoid_height_m: f64,
    /// Left out, it is not removed: the 1PPS is timed at the antenna input.
    pub(crate) cable_delay_ns: Option<u32>,
}

impl Antenna {
    pub(crate) fn geodetic(&self) -> Geodetic {
        Geodetic {
            latitude_deg: self.latitude_deg,
            longitude_deg: self.longitude_deg,
            ellipsoid_height_m: self.ellipsoid_height_m,
        }
    }

    pub(crate) fn cable_delay(&self) -> Option<Nanoseconds<u32>> {
        self.cable_delay_ns.map(Nanoseconds)
    }
}

impl Antennas {
    pub(crate) fn parse(text: &str) -> Result<Self> {
        // The error's own display quotes the line, which may be a position.
        let antennas: Self = toml::from_str(text).map_err(|error| {
            let line = error.span().map_or(0, |span| text[..span.start].matches('\n').count() + 1);
            anyhow!("line {line}: {}", error.message())
        })?;
        antennas.check()?;
        Ok(antennas)
    }

    /// The antennas in the file at `path`; none if there is no file.
    pub(crate) fn load(path: &Path) -> Result<Self> {
        Self::parse(&read(path)?).with_context(|| format!("checking {}", path.display()))
    }

    /// The `[[antenna]]` named `name`.
    pub(crate) fn named(&self, name: &str) -> Result<&Antenna> {
        self.antennas
            .iter()
            .find(|a| a.name == name)
            .with_context(|| format!("no [[antenna]] in the antennas file is named {name}"))
    }

    fn check(&self) -> Result<()> {
        for (i, antenna) in self.antennas.iter().enumerate() {
            ensure!(
                self.antennas[..i].iter().all(|a| a.name != antenna.name),
                "two [[antenna]]s are named {}",
                antenna.name
            );
            // Checked once here, not by each command that converts it.
            antenna.geodetic().to_position().with_context(|| format!("antenna {}", antenna.name))?;
        }
        Ok(())
    }
}

/// `$XDG_CONFIG_HOME/gps/antennas.toml`, else `~/.config/gps/antennas.toml`.
pub(crate) fn default_path() -> Result<PathBuf> {
    Ok(config_home()?.join("gps").join("antennas.toml"))
}

/// The file's text; empty if there is no file.
fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        read => read.with_context(|| format!("reading {}", path.display())),
    }
}

/// What `antenna set` did to the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edited {
    Added,
    Moved { from: Position, to: Position },
}

/// `antenna set`: `name`'s position, and its cable delay if given, written
/// into the file at `path`, a new `[[antenna]]` if none has that name and
/// a new file if there is none.  Comments and layout are kept; the file is
/// checked before it is written, and replaced whole.
pub(crate) fn set(path: &Path, name: &str, at: Geodetic, cable_delay_ns: Option<u32>) -> Result<Edited> {
    let text = read(path)?;
    let old = Antennas::parse(&text).with_context(|| format!("checking {}", path.display()))?;
    let mut doc: DocumentMut = text.parse().with_context(|| format!("parsing {}", path.display()))?;
    let antennas = doc
        .entry("antenna")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .context("antenna is not [[antenna]]")?;
    let named = |table: &Table| table.get("name").and_then(Item::as_str) == Some(name);
    if !antennas.iter().any(named) {
        let mut table = Table::new();
        table["name"] = value(name);
        antennas.push(table);
    }
    let table = antennas.iter_mut().find(|table| named(table)).context("the [[antenna]] just added")?;
    table["latitude_deg"] = value(at.latitude_deg);
    table["longitude_deg"] = value(at.longitude_deg);
    table["ellipsoid_height_m"] = value(at.ellipsoid_height_m);
    if let Some(delay) = cable_delay_ns {
        table["cable_delay_ns"] = value(i64::from(delay));
    }
    let edited = doc.to_string();
    let new = Antennas::parse(&edited).context("the edited antennas")?;
    replace(path, &edited)?;
    let to = new.named(name)?.geodetic().to_position()?;
    Ok(match old.named(name) {
        Ok(antenna) => Edited::Moved { from: antenna.geodetic().to_position()?, to },
        Err(_) => Edited::Added,
    })
}

/// The file at `path` replaced whole by `text`, its mode kept; made, and
/// its directory, if there is none.
fn replace(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    let temporary = path.with_extension("toml.new");
    let writing = || format!("writing {}", temporary.display());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(OWNER_ONLY)
        .open(&temporary)
        .with_context(writing)?;
    file.write_all(text.as_bytes()).with_context(writing)?;
    if path.exists() {
        std::fs::set_permissions(&temporary, std::fs::metadata(path)?.permissions())?;
    }
    std::fs::rename(&temporary, path).with_context(|| format!("replacing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::{Antennas, Edited, Geodetic, OWNER_ONLY, set};

    const EXAMPLE: &str = r#"
[[antenna]]
name = "roof"
latitude_deg = 10.0
longitude_deg = 20.0
ellipsoid_height_m = 30.0
cable_delay_ns = 60

[[antenna]]
name = "mast"
latitude_deg = 11.0
longitude_deg = 21.0
ellipsoid_height_m = 31.0
"#;
    /// [`EXAMPLE`]'s first antenna, and its cable delay.
    const ROOF: &str = "roof";
    const ROOF_CABLE_NS: u32 = 60;
    /// An antenna `antenna set` adds.
    const ATTIC: &str = "attic";
    const ATTIC_CABLE_NS: u32 = 75;
    /// A comment `antenna set` must keep.
    const COMMENT: &str = "# kept by antenna set";
    /// Past `@@As`'s 90 degrees (p. 94).
    const NOT_A_LATITUDE: f64 = 91.0;
    /// A file's permission bits, of its whole mode.
    const PERMISSION_BITS: u32 = 0o777;

    #[test]
    fn rejects_a_position_out_of_range_a_repeated_name_and_an_unknown_key() {
        assert_eq!(Antennas::parse(EXAMPLE).expect("valid").antennas.len(), 2);
        for (good, bad) in [
            ("latitude_deg = 10.0", "latitude_deg = 91.0"),
            ("name = \"mast\"", "name = \"roof\""),
            ("ellipsoid_height_m = 31.0", "msl_height_m = 31.0"),
        ] {
            assert!(Antennas::parse(&EXAMPLE.replace(good, bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_parse_error_names_the_line_without_quoting_it() {
        let error = Antennas::parse(&EXAMPLE.replace("latitude_deg = 10.0", "latitude = 10.0"));
        let shown = format!("{:#}", error.expect_err("unknown key"));
        assert!(shown.starts_with("line 4: unknown field"), "{shown}");
        assert!(!shown.contains("10.0"), "{shown}");
    }

    #[test]
    fn set_moves_or_adds_one_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("cnsclockii-antenna-set-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("makes a directory");
        let path = dir.join("antennas.toml");
        std::fs::write(&path, format!("{COMMENT}\n{EXAMPLE}")).expect("writes");
        let moved = Geodetic { latitude_deg: 10.5, longitude_deg: 20.0, ellipsoid_height_m: 30.0 };
        assert!(matches!(set(&path, ROOF, moved, None).expect("edits"), Edited::Moved { .. }));
        let attic = Geodetic { latitude_deg: 1.0, longitude_deg: 2.0, ellipsoid_height_m: 3.0 };
        assert_eq!(set(&path, ATTIC, attic, Some(ATTIC_CABLE_NS)).expect("edits"), Edited::Added);
        let text = std::fs::read_to_string(&path).expect("reads");
        assert!(text.starts_with(COMMENT));
        let antennas = Antennas::load(&path).expect("valid");
        assert_eq!(antennas.antennas.len(), 3);
        let roof = antennas.named(ROOF).expect("there");
        assert_eq!(roof.geodetic(), moved);
        assert_eq!(roof.cable_delay_ns, Some(ROOF_CABLE_NS));
        assert_eq!(antennas.named(ATTIC).expect("added").cable_delay_ns, Some(ATTIC_CABLE_NS));
        let far = Geodetic { latitude_deg: NOT_A_LATITUDE, ..moved };
        assert!(set(&path, ROOF, far, None).is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("reads"), text);
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn no_file_is_no_antennas_and_set_makes_one_only_its_owner_reads() {
        let dir = std::env::temp_dir().join(format!("cnsclockii-antennas-new-{}", std::process::id()));
        let path = dir.join("gps").join("antennas.toml");
        assert_eq!(Antennas::load(&path).expect("none"), Antennas::default());
        let attic = Geodetic { latitude_deg: 1.0, longitude_deg: 2.0, ellipsoid_height_m: 3.0 };
        assert_eq!(set(&path, ATTIC, attic, None).expect("makes it"), Edited::Added);
        assert_eq!(Antennas::load(&path).expect("valid").named(ATTIC).expect("added").geodetic(), attic);
        let mode = std::fs::metadata(&path).expect("there").permissions().mode();
        assert_eq!(mode & PERMISSION_BITS, OWNER_ONLY);
        std::fs::remove_dir_all(dir).expect("cleans up");
    }
}
