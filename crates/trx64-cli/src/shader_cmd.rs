//! `/shader` — RetroArch `.slangp` presets on the GPU window (fork, P3).
//!
//! The verb sets the WANTED state (a preset path and parameter overrides); the GPU
//! window brings its renderer to that state on its next frame, and again whenever it
//! builds a new renderer (window reopened, backend switched). The window reports back
//! what is loaded and the preset's parameters, which is what `/shader params` lists.
//!
//! `/shader save` writes the overrides as a RetroArch "#reference" preset: one line
//! pointing at the original plus one line per changed parameter, so it loads in
//! RetroArch and in Denise too.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use trx64_gpu::{ShaderParam, ShaderStatus};

/// What the user asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderWanted {
    pub path: Option<PathBuf>,
    /// Parameter id → value, for parameters changed from the preset's own value.
    pub params: BTreeMap<String, f32>,
    /// Bumped by every `/shader load`, so loading the same file again (after fixing it, or
    /// after a failed compile) recompiles it instead of keeping the old result.
    pub load_seq: u64,
}

/// What the window last reported.
#[derive(Clone, Debug, Default)]
pub struct ShaderReport {
    pub window: bool,
    pub status: ShaderStatus,
    pub params: Vec<ShaderParam>,
}

#[derive(Default)]
pub struct ShaderShared {
    wanted: Mutex<ShaderWanted>,
    generation: AtomicU64,
    report: Mutex<ShaderReport>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub const HELP: &str = "\
/shader                        what is loaded (or loading, or why it failed)
/shader load <file.slangp>     a RetroArch slang preset (e.g. slang-shaders/crt/crt-geom.slangp)
/shader off                    back to the plain scaler (/display scale, filter)
/shader params [text]          the preset's parameters (those matching text)
/shader param <name> <value>   set one (clamped to its range)
/shader reset [<name>]         parameters back to the preset's values
/shader save <file.slangp>     the preset + your parameter changes, as a #reference preset
Shader presets: https://github.com/libretro/slang-shaders (needs the GPU renderer).";

impl ShaderShared {
    pub fn wanted(&self) -> ShaderWanted {
        lock(&self.wanted).clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn update(&self, f: impl FnOnce(&mut ShaderWanted)) {
        f(&mut lock(&self.wanted));
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// The window's report (it calls this as things change).
    pub fn set_report(&self, r: ShaderReport) {
        *lock(&self.report) = r;
    }

    pub fn report(&self) -> ShaderReport {
        lock(&self.report).clone()
    }

    /// One line for `/display` and `/shader`.
    pub fn summary(&self) -> String {
        let w = self.wanted();
        let r = self.report();
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let overrides = if w.params.is_empty() { String::new() } else { format!(", {} parameter(s) changed", w.params.len()) };
        if let Some(e) = &r.status.error {
            return format!("failed — {e}");
        }
        if let Some(p) = &r.status.loading {
            return format!("compiling {} …", name(p));
        }
        match (&w.path, &r.status.active) {
            (None, _) => "off".into(),
            (Some(p), Some((a, passes))) if a == p => format!("{} ({passes} passes{overrides})", name(p)),
            (Some(p), _) if !r.window => format!("{} (loads when the GPU window opens{overrides})", name(p)),
            (Some(p), _) => format!("{} (waiting{overrides})", name(p)),
        }
    }

    /// `/shader …`
    pub fn apply_verb(&self, args: &[&str]) -> Result<String, String> {
        let sub = args.first().map(|s| s.to_ascii_lowercase());
        let rest = args.get(1..).unwrap_or(&[]).join(" ");
        match sub.as_deref() {
            None | Some("status") => Ok(format!("shader: {}", self.summary())),
            Some("help") | Some("?") => Ok(HELP.to_string()),
            Some("off") | Some("none") => {
                self.update(|w| *w = ShaderWanted::default());
                Ok("shader: off".into())
            }
            Some("load") => {
                let path = load_path(&rest)?;
                self.update(|w| {
                    w.path = Some(path.clone());
                    w.params.clear();
                    w.load_seq = w.load_seq.wrapping_add(1);
                });
                Ok(format!("shader: loading {}", path.display()))
            }
            Some("params") => Ok(self.list_params(rest.trim())),
            Some("param") | Some("set") => {
                let (Some(id), Some(v)) = (args.get(1), args.get(2)) else {
                    return Err("shader param <name> <value>".into());
                };
                let v: f32 = v.parse().map_err(|_| format!("shader param: '{v}' is not a number"))?;
                let r = self.report();
                let (id, v) = match r.params.iter().find(|p| p.id.eq_ignore_ascii_case(id)) {
                    Some(p) => (p.id.clone(), v.clamp(p.minimum.min(p.maximum), p.maximum.max(p.minimum))),
                    None if !r.params.is_empty() => return Err(format!("shader: no parameter '{id}' — see /shader params")),
                    // Not loaded yet: keep it; it applies if the preset has it.
                    None => (id.to_string(), v),
                };
                self.update(|w| {
                    w.params.insert(id.clone(), v);
                });
                Ok(format!("shader: {id} = {v}"))
            }
            Some("reset") => {
                let id = rest.trim().to_string();
                self.update(|w| {
                    if id.is_empty() {
                        w.params.clear();
                    } else {
                        w.params.retain(|k, _| !k.eq_ignore_ascii_case(&id));
                    }
                });
                Ok(if id.is_empty() { "shader: parameters reset".into() } else { format!("shader: {id} reset") })
            }
            Some("save") => {
                let w = self.wanted();
                let src = w.path.ok_or("shader save: no preset loaded")?;
                let dest = PathBuf::from(rest.trim().trim_matches('"'));
                if dest.as_os_str().is_empty() {
                    return Err("shader save <file.slangp>".into());
                }
                let dest = if dest.extension().is_none() { dest.with_extension("slangp") } else { dest };
                // Saving over the loaded preset would replace it with a #reference to itself.
                if std::fs::canonicalize(&dest).map(strip_verbatim).ok().as_deref() == Some(src.as_path()) {
                    return Err(format!("shader save: {} is the loaded preset itself — save under another name", dest.display()));
                }
                let text = reference_preset(&src, &dest, &w.params);
                std::fs::write(&dest, text).map_err(|e| format!("shader save: {}: {e}", dest.display()))?;
                Ok(format!("shader: saved {} ({} parameter(s))", dest.display(), w.params.len()))
            }
            Some(other) => Err(format!("shader: unknown '{other}' — see /shader help")),
        }
    }

    fn list_params(&self, filter: &str) -> String {
        let r = self.report();
        if r.params.is_empty() {
            return format!("shader: {} — no parameters to show", self.summary());
        }
        let wanted = self.wanted();
        let f = filter.to_ascii_lowercase();
        let mut out = format!("shader: {}\n", self.summary());
        let mut shown = 0;
        for p in &r.params {
            if !f.is_empty() && !p.id.to_ascii_lowercase().contains(&f) && !p.description.to_ascii_lowercase().contains(&f) {
                continue;
            }
            let mark = if wanted.params.contains_key(&p.id) { "*" } else { " " };
            out.push_str(&format!(
                "{mark} {:<24} {:>8} [{} … {}, step {}]  {}\n",
                p.id,
                trim_num(p.value),
                trim_num(p.minimum),
                trim_num(p.maximum),
                trim_num(p.step),
                p.description.trim()
            ));
            shown += 1;
        }
        out.push_str(&format!("{shown} of {} parameters; * = changed from the preset", r.params.len()));
        out
    }
}

/// `/shader load` argument → an existing preset file (spaces allowed, quotes trimmed).
fn load_path(arg: &str) -> Result<PathBuf, String> {
    let s = arg.trim().trim_matches('"');
    if s.is_empty() {
        return Err("shader load <file.slangp>".into());
    }
    let p = PathBuf::from(s);
    if p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("slangp")) != Some(true) {
        return Err(format!("shader load: '{s}' is not a .slangp preset (.slang files are single passes inside one)"));
    }
    let p = std::fs::canonicalize(&p).map_err(|e| format!("shader load: {s}: {e}"))?;
    Ok(strip_verbatim(p))
}

/// Windows `canonicalize` gives `\\?\C:\…`; keep paths people can read and paste.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

/// A RetroArch reference preset: `#reference "<src relative to dest>"` and the
/// overridden parameters.
pub fn reference_preset(src: &Path, dest: &Path, params: &BTreeMap<String, f32>) -> String {
    let dest_dir = dest.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let dest_dir = if dest_dir.as_os_str().is_empty() { PathBuf::from(".") } else { dest_dir };
    let dest_dir = std::fs::canonicalize(&dest_dir).map(strip_verbatim).unwrap_or(dest_dir);
    let reference = relative_to(src, &dest_dir).unwrap_or_else(|| src.to_path_buf());
    let mut out = format!("#reference \"{}\"\n", reference.to_string_lossy().replace('\\', "/"));
    for (k, v) in params {
        out.push_str(&format!("{k} = \"{}\"\n", trim_num(*v)));
    }
    out
}

/// `path` relative to directory `base`, when both are absolute on the same root.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    let a: Vec<Component> = path.components().collect();
    let b: Vec<Component> = base.components().collect();
    match (a.first(), b.first()) {
        (Some(x), Some(y)) if x == y => {}
        _ => return None,
    }
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut r = PathBuf::new();
    for _ in common..b.len() {
        r.push("..");
    }
    for c in &a[common..] {
        r.push(c.as_os_str());
    }
    Some(r)
}

fn trim_num(v: f32) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param(id: &str, min: f32, max: f32) -> ShaderParam {
        ShaderParam {
            id: id.into(),
            description: format!("{id} description"),
            value: 1.0,
            initial: 1.0,
            minimum: min,
            maximum: max,
            step: 0.05,
        }
    }

    #[test]
    fn params_are_validated_and_clamped_against_the_loaded_preset() {
        let s = ShaderShared::default();
        s.update(|w| w.path = Some("x.slangp".into()));
        s.set_report(ShaderReport { window: true, params: vec![param("CRTgamma", 0.1, 5.0)], ..Default::default() });
        assert_eq!(s.apply_verb(&["param", "crtgamma", "9"]).unwrap(), "shader: CRTgamma = 5");
        assert_eq!(s.wanted().params.get("CRTgamma"), Some(&5.0));
        assert!(s.apply_verb(&["param", "nope", "1"]).is_err());
        assert!(s.apply_verb(&["param", "CRTgamma", "x"]).is_err());
        s.apply_verb(&["reset", "CRTGAMMA"]).unwrap();
        assert!(s.wanted().params.is_empty());
    }

    #[test]
    fn params_before_loading_are_kept_for_later() {
        let s = ShaderShared::default();
        s.apply_verb(&["param", "anything", "2.5"]).unwrap();
        assert_eq!(s.wanted().params.get("anything"), Some(&2.5));
    }

    #[test]
    fn load_rejects_missing_and_non_preset_files() {
        let s = ShaderShared::default();
        assert!(s.apply_verb(&["load"]).is_err());
        assert!(s.apply_verb(&["load", "nothing-here.slangp"]).is_err());
        assert!(s.apply_verb(&["load", "pass.slang"]).is_err());
        let g = s.generation();
        s.apply_verb(&["off"]).unwrap();
        assert!(s.generation() > g);
    }

    #[test]
    fn reference_preset_points_back_relatively_and_lists_changes() {
        let dir = std::env::temp_dir().join(format!("trx64-shader-test-{}", std::process::id()));
        let shaders = dir.join("slang").join("crt");
        let mine = dir.join("mine");
        std::fs::create_dir_all(&shaders).unwrap();
        std::fs::create_dir_all(&mine).unwrap();
        let src = strip_verbatim(std::fs::canonicalize(&shaders).unwrap()).join("crt-geom.slangp");
        let params = BTreeMap::from([("CRTgamma".to_string(), 2.2f32), ("cornersize".to_string(), 0.0f32)]);
        let text = reference_preset(&src, &mine.join("geom.slangp"), &params);
        assert_eq!(text, "#reference \"../slang/crt/crt-geom.slangp\"\nCRTgamma = \"2.2\"\ncornersize = \"0\"\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn numbers_print_short() {
        assert_eq!(trim_num(1.0), "1");
        assert_eq!(trim_num(0.25), "0.25");
        assert_eq!(trim_num(-0.0), "0");
        assert_eq!(trim_num(2.12345), "2.1235");
    }
}
