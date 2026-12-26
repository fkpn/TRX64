//! Fork, P6 — speeder presets: `speeders.toml` in a ROM directory names each fast-loader
//! product (SpeedDOS, Professional DOS, ...) and the hardware pieces and ROMs it is made of,
//! so `/speeder <name>` sets all of them at once (Denise's "Fast Loader" presets, but the
//! user's own file).
//!
//! ```toml
//! [profdos-r4]
//! name       = "Professional DOS R4 (user port)"
//! parallel   = "standard"
//! driveram   = "4000"
//! driveboard = "profdos-r3r4"
//! expanded   = "ProfessionalDOS/R3-R4/expanded_1541.rom"
//! kernal     = "ProfessionalDOS/R3-R4/kernal_userport_release_4.rom"
//! ```
//!
//! A key left out is the stock setting (no cable, no RAM, no board, the ROM directory's
//! KERNAL and DOS), so a preset says everything about the setup. ROM paths are relative to
//! the file's folder.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The preset file's name, looked for in each ROM directory.
pub const PRESET_FILE: &str = "speeders.toml";

/// One preset as written in the file.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Preset {
    /// What `/speeder list` shows.
    pub name: Option<String>,
    /// The user-port parallel cable: "standard" (or "none").
    pub parallel: Option<String>,
    /// Drive RAM expansion banks: "4000", "6000,8000" (or "none").
    pub driveram: Option<String>,
    /// The board in the drive: "profdos-r3r4" (or "none").
    pub driveboard: Option<String>,
    /// The board's ROM (Denise's "Expanded" slot).
    pub expanded: Option<String>,
    /// The drive DOS (Denise's 1541 slot); left out: the ROM directory's.
    pub drive: Option<String>,
    /// The 32 KiB DOS for a 1570/1571 (Denise's 1571 slot). Only a preset that has it can be
    /// set on a 1570/1571 drive; the other presets are for a 1541.
    pub drive1571: Option<String>,
    /// The C64 KERNAL; left out: the ROM directory's. With `fastloader` it goes into that
    /// cartridge instead of the KERNAL socket.
    pub kernal: Option<String>,
    /// The C64 BASIC (8 KiB); left out: the ROM directory's.
    pub basic: Option<String>,
    /// An expansion-port fast-loader cartridge: "profdos". Its ROM is `kernal`.
    pub fastloader: Option<String>,
}

/// A loaded preset file.
#[derive(Clone, Debug)]
pub struct PresetFile {
    /// Where it was read from; ROM paths are relative to its folder.
    pub path: PathBuf,
    pub presets: BTreeMap<String, Preset>,
}

impl PresetFile {
    /// Parse the file's text; `path` is where it came from.
    pub fn parse(text: &str, path: &Path) -> Result<Self, String> {
        let raw: BTreeMap<String, Preset> =
            toml::from_str(text).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut presets = BTreeMap::new();
        for (k, p) in raw {
            let key = preset_key(&k);
            p.check().map_err(|e| format!("{}: [{k}]: {e}", path.display()))?;
            presets.insert(key, p);
        }
        Ok(PresetFile { path: path.to_path_buf(), presets })
    }

    /// The first [`PRESET_FILE`] in `dirs`, or `None` when there is none.
    pub fn find(dirs: &[PathBuf]) -> Result<Option<Self>, String> {
        for d in dirs {
            let p = d.join(PRESET_FILE);
            if p.is_file() {
                let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                return Self::parse(&text, &p).map(Some);
            }
        }
        Ok(None)
    }

    /// A preset by name (case and `_`/space are ignored).
    pub fn get(&self, name: &str) -> Option<&Preset> {
        self.presets.get(&preset_key(name))
    }

    /// A ROM path from the file, made absolute against the file's folder.
    pub fn rom_path(&self, rel: &str) -> PathBuf {
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.path.parent().unwrap_or(Path::new(".")).join(p)
        }
    }
}

/// A preset's name as the file's table and a request both spell it: lower case, `_` and
/// spaces as `-`.
fn preset_key(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace(['_', ' '], "-")
}

impl Preset {
    /// The names in the preset must be ones the hardware knows.
    fn check(&self) -> Result<(), String> {
        if let Some(c) = &self.parallel {
            crate::parallel::ParallelCableKind::parse(c).ok_or_else(|| format!("parallel: unknown cable '{c}'"))?;
        }
        if let Some(b) = &self.driveram {
            crate::drive::parse_ram_expansion(b).map_err(|e| format!("driveram: {e}"))?;
        }
        if let Some(b) = &self.driveboard {
            crate::drive_speeder::SpeederKind::parse(b).ok_or_else(|| format!("driveboard: unknown board '{b}'"))?;
        }
        if let Some(f) = &self.fastloader {
            if !matches!(f.to_ascii_lowercase().as_str(), "none" | "off") {
                crate::fastloader::FastloaderKind::parse(f)
                    .ok_or_else(|| format!("fastloader: unknown cartridge '{f}'"))?;
                if self.kernal.is_none() {
                    return Err("fastloader: the cartridge's ROM goes in `kernal`".into());
                }
            }
        }
        if self.expanded.is_some() && self.driveboard.as_deref().map_or(true, |b| b.eq_ignore_ascii_case("none")) {
            return Err("expanded: a board ROM needs a `driveboard`".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
[profdos-r4]
name = "Professional DOS R4"
parallel = "standard"
driveram = "4000"
driveboard = "profdos-r3r4"
expanded = "pd/expanded_1541.rom"
kernal = "pd/kernal_userport_release_4.rom"

[ProfDOS-R3]
parallel = "standard"
driveram = "4000"
driveboard = "profdos-r4"
expanded = "pd/expanded_1541.rom"
kernal = "pd/kernal_expansionport_release_3.rom"
fastloader = "profdos"

[speeddos]
parallel = "standard"
kernal = "C:/abs/speeddos.rom"
"#;

    #[test]
    fn presets_parse_and_resolve() {
        let f = PresetFile::parse(FILE, Path::new("roms/speeders.toml")).unwrap();
        assert_eq!(f.presets.len(), 3);
        let p = f.get("ProfDOS_R4").unwrap();
        assert_eq!(p.driveram.as_deref(), Some("4000"));
        assert_eq!(f.rom_path(p.expanded.as_ref().unwrap()), Path::new("roms").join("pd/expanded_1541.rom"));
        // The section name is matched without case.
        assert_eq!(f.get("profdos-r3").unwrap().fastloader.as_deref(), Some("profdos"));
        assert!(f.get("speeddos").unwrap().driveboard.is_none());
        // A section spelt with `_` or spaces is found however the request spells it.
        let g = PresetFile::parse("[\"My_Speeder 2\"]\nparallel = \"standard\"\n", Path::new("s.toml")).unwrap();
        assert!(g.get("my-speeder-2").is_some() && g.get("My_Speeder_2").is_some());
    }

    #[test]
    fn mistakes_are_named() {
        let bad = |t: &str| PresetFile::parse(t, Path::new("s.toml")).unwrap_err();
        assert!(bad("[x]\nboard = \"profdos\"\n").contains("unknown field"));
        assert!(bad("[x]\ndriveboard = \"warp9\"\n").contains("unknown board"));
        assert!(bad("[x]\nparallel = \"dolphin9\"\n").contains("unknown cable"));
        assert!(bad("[x]\nfastloader = \"profdos\"\n").contains("kernal"));
        assert!(bad("[x]\nexpanded = \"a.rom\"\n").contains("driveboard"));
    }
}
