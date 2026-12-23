//! USB / Bluetooth gamepads as C64 joysticks (fork, P2a), through `gilrs`
//! (Windows.Gaming.Input on Windows, evdev on Linux, IOKit on macOS; SDL's controller
//! database for the button layout).
//!
//! - Pads are numbered in the order they connect (hot-plug). Pad 1 drives control
//!   port 2 and pad 2 drives port 1 by default — most single-player C64 games read
//!   port 2. `/pad swap` (or a button mapped to `swap`) exchanges them.
//! - The d-pad and (optionally) the left stick are the four directions; the stick is
//!   read 8-way with a radial dead zone.
//! - Every other button maps to `fire`, a direction (`up` = jump in many games),
//!   `autofire`, `swap`, or a C64 key (`SPACE`, `F1`, `RUN_STOP`, any c64re key id).
//! - Settings persist in `~/.trx64/gamepad.toml`; every `/pad` change saves.
//!
//! The thread waits on gilrs events and recomputes the whole picture from the pads'
//! current state after each batch, so nothing can be missed or left stuck by a lost
//! release event. Joystick changes go through the engine's mixer ([`crate::joymix`]),
//! so a pad and the WASD keyboard joystick can share a port.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::joymix::{JoyBits, JoySource};

// ── buttons and actions ──────────────────────────────────────────────────────

/// The mappable buttons (the d-pad is always the four directions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PadButton {
    South,
    East,
    West,
    North,
    LeftBumper,
    RightBumper,
    LeftTrigger,
    RightTrigger,
    Select,
    Start,
    Mode,
    LeftThumb,
    RightThumb,
    C,
    Z,
}

pub const ALL_BUTTONS: [PadButton; 15] = [
    PadButton::South,
    PadButton::East,
    PadButton::West,
    PadButton::North,
    PadButton::LeftBumper,
    PadButton::RightBumper,
    PadButton::LeftTrigger,
    PadButton::RightTrigger,
    PadButton::Select,
    PadButton::Start,
    PadButton::Mode,
    PadButton::LeftThumb,
    PadButton::RightThumb,
    PadButton::C,
    PadButton::Z,
];

impl PadButton {
    /// The name used in `/pad map` and the settings file.
    pub fn name(self) -> &'static str {
        match self {
            PadButton::South => "south",
            PadButton::East => "east",
            PadButton::West => "west",
            PadButton::North => "north",
            PadButton::LeftBumper => "lb",
            PadButton::RightBumper => "rb",
            PadButton::LeftTrigger => "lt",
            PadButton::RightTrigger => "rt",
            PadButton::Select => "select",
            PadButton::Start => "start",
            PadButton::Mode => "mode",
            PadButton::LeftThumb => "lthumb",
            PadButton::RightThumb => "rthumb",
            PadButton::C => "c",
            PadButton::Z => "z",
        }
    }

    /// What it is called on the common pads, for `/pad`.
    fn label(self) -> &'static str {
        match self {
            PadButton::South => "A / Cross",
            PadButton::East => "B / Circle",
            PadButton::West => "X / Square",
            PadButton::North => "Y / Triangle",
            PadButton::LeftBumper => "LB / L1",
            PadButton::RightBumper => "RB / R1",
            PadButton::LeftTrigger => "LT / L2",
            PadButton::RightTrigger => "RT / R2",
            PadButton::Select => "View / Back / Share",
            PadButton::Start => "Menu / Start / Options",
            PadButton::Mode => "Guide / PS",
            PadButton::LeftThumb => "left stick click",
            PadButton::RightThumb => "right stick click",
            PadButton::C => "C",
            PadButton::Z => "Z",
        }
    }

    /// Canonical names plus the Xbox / PlayStation names people will type.
    pub fn parse(s: &str) -> Option<PadButton> {
        let s = s.to_ascii_lowercase();
        let b = match s.as_str() {
            "south" | "a" | "cross" => PadButton::South,
            "east" | "b" | "circle" => PadButton::East,
            "west" | "x" | "square" => PadButton::West,
            "north" | "y" | "triangle" => PadButton::North,
            "lb" | "l1" => PadButton::LeftBumper,
            "rb" | "r1" => PadButton::RightBumper,
            "lt" | "l2" => PadButton::LeftTrigger,
            "rt" | "r2" => PadButton::RightTrigger,
            "select" | "back" | "view" | "share" => PadButton::Select,
            "start" | "menu" | "options" => PadButton::Start,
            "mode" | "guide" | "home" | "ps" => PadButton::Mode,
            "lthumb" | "l3" => PadButton::LeftThumb,
            "rthumb" | "r3" => PadButton::RightThumb,
            "c" => PadButton::C,
            "z" => PadButton::Z,
            _ => return None,
        };
        Some(b)
    }

    fn to_gilrs(self) -> gilrs::Button {
        use gilrs::Button as G;
        match self {
            PadButton::South => G::South,
            PadButton::East => G::East,
            PadButton::West => G::West,
            PadButton::North => G::North,
            PadButton::LeftBumper => G::LeftTrigger,
            PadButton::RightBumper => G::RightTrigger,
            PadButton::LeftTrigger => G::LeftTrigger2,
            PadButton::RightTrigger => G::RightTrigger2,
            PadButton::Select => G::Select,
            PadButton::Start => G::Start,
            PadButton::Mode => G::Mode,
            PadButton::LeftThumb => G::LeftThumb,
            PadButton::RightThumb => G::RightThumb,
            PadButton::C => G::C,
            PadButton::Z => G::Z,
        }
    }
}

/// What a button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Fire,
    Up,
    Down,
    Left,
    Right,
    /// Fire, pulsed at `autofire_hz` while held.
    Autofire,
    /// Exchange the ports of pads 1 and 2 (on press).
    SwapPorts,
    /// Hold a C64 key (a c64re key id: `SPACE`, `F1`, `RUN_STOP`, `A`, …).
    Key(String),
}

impl Action {
    pub fn parse(s: &str) -> Result<Action, String> {
        let lower = s.to_ascii_lowercase();
        Ok(match lower.as_str() {
            "none" | "off" | "-" => Action::None,
            "fire" => Action::Fire,
            "up" => Action::Up,
            "down" => Action::Down,
            "left" => Action::Left,
            "right" => Action::Right,
            "autofire" | "auto" => Action::Autofire,
            "swap" => Action::SwapPorts,
            _ => {
                let key = lower.strip_prefix("key:").unwrap_or(&lower);
                let key = match key {
                    "enter" => "RETURN".to_string(),
                    "runstop" | "run/stop" | "stop" => "RUN_STOP".to_string(),
                    "cbm" | "commodore" => "C_EQ".to_string(),
                    k => k.to_ascii_uppercase(),
                };
                if !trx64_core::keyboard::is_key_name(&key) {
                    return Err(format!(
                        "'{s}': not an action (fire up down left right autofire swap none) or a C64 key (SPACE, RETURN, RUN_STOP, F1, A, 1, …)"
                    ));
                }
                Action::Key(key)
            }
        })
    }

    pub fn name(&self) -> String {
        match self {
            Action::None => "none".into(),
            Action::Fire => "fire".into(),
            Action::Up => "up".into(),
            Action::Down => "down".into(),
            Action::Left => "left".into(),
            Action::Right => "right".into(),
            Action::Autofire => "autofire".into(),
            Action::SwapPorts => "swap".into(),
            Action::Key(k) => k.clone(),
        }
    }
}

// ── settings ──────────────────────────────────────────────────────────────────

/// Everything `/pad` sets; saved as `~/.trx64/gamepad.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PadConfig {
    /// Gamepads drive the C64 at all.
    pub enabled: bool,
    /// The left stick moves the joystick too (the d-pad always does).
    pub stick: bool,
    /// Stick dead zone, as a fraction of full deflection.
    pub deadzone: f32,
    /// Autofire presses per second.
    pub autofire_hz: f32,
    /// The control port of pad 1, pad 2, …: 1, 2, or 0 (not connected to the C64).
    pub ports: Vec<u8>,
    /// Button name → action name.
    pub buttons: BTreeMap<String, String>,
}

impl Default for PadConfig {
    fn default() -> Self {
        let buttons = [
            (PadButton::South, "fire"),
            (PadButton::East, "up"),
            (PadButton::West, "autofire"),
            (PadButton::North, "SPACE"),
            (PadButton::RightTrigger, "fire"),
            (PadButton::LeftTrigger, "autofire"),
            (PadButton::Start, "RETURN"),
            (PadButton::Select, "F1"),
        ]
        .into_iter()
        .map(|(b, a)| (b.name().to_string(), a.to_string()))
        .collect();
        PadConfig { enabled: true, stick: true, deadzone: 0.4, autofire_hz: 10.0, ports: vec![2, 1], buttons }
    }
}

impl PadConfig {
    /// The control port pad `slot` (0-based) drives; 0 = none.
    pub fn port_for(&self, slot: usize) -> u8 {
        self.ports.get(slot).copied().filter(|p| *p <= 2).unwrap_or(0)
    }

    /// Every button's action (unknown or unparsable entries are `None`).
    pub fn mapping(&self) -> Vec<(PadButton, Action)> {
        ALL_BUTTONS
            .iter()
            .map(|b| (*b, self.buttons.get(b.name()).and_then(|a| Action::parse(a).ok()).unwrap_or(Action::None)))
            .collect()
    }

    fn swap(&mut self) {
        while self.ports.len() < 2 {
            self.ports.push(0);
        }
        self.ports.swap(0, 1);
    }
}

// ── the pure part: pad state → joystick bits + held keys ─────────────────────

/// One pad's controls at this instant.
#[derive(Clone, Debug, Default)]
pub struct PadInput {
    /// The d-pad.
    pub dpad: JoyBits,
    /// Left stick, x right / y up, each -1..=1.
    pub stick: (f32, f32),
    pub pressed: BTreeSet<PadButton>,
}

/// What all pads together ask for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    /// Control port 1 and 2.
    pub ports: [JoyBits; 2],
    /// C64 keys to hold.
    pub keys: BTreeSet<String>,
    /// A `swap` button is held.
    pub swap_held: bool,
    /// An `autofire` button is held (whether or not this instant is a "fire" pulse).
    pub autofire_held: bool,
}

/// The stick as an 8-way joystick: nothing inside `deadzone`, otherwise the nearest of
/// the eight 45° directions (so a diagonal needs a diagonal push, not just two axes past
/// a threshold).
pub fn stick_dirs(x: f32, y: f32, deadzone: f32) -> JoyBits {
    if x.hypot(y) < deadzone.max(0.0) {
        return JoyBits::default();
    }
    let sector = ((y.atan2(x).to_degrees() / 45.0).round() as i32).rem_euclid(8);
    let (up, down, left, right) = match sector {
        0 => (false, false, false, true),
        1 => (true, false, false, true),
        2 => (true, false, false, false),
        3 => (true, false, true, false),
        4 => (false, false, true, false),
        5 => (false, true, true, false),
        6 => (false, true, false, false),
        _ => (false, true, false, true),
    };
    JoyBits { up, down, left, right, fire: false }
}

/// Autofire's fire switch `held_for` after the button went down: closed for the first
/// half of each period, so the first press lands at once.
pub fn autofire_on(held_for: Duration, hz: f32) -> bool {
    if hz <= 0.0 {
        return true;
    }
    ((held_for.as_secs_f64() * hz as f64 * 2.0) as u64) % 2 == 0
}

/// Combine every pad (with the port it drives) into port states and held keys.
/// `autofire_phase` is [`autofire_on`] for the current autofire hold.
pub fn resolve(pads: &[(u8, &PadInput)], map: &[(PadButton, Action)], cfg: &PadConfig, autofire_phase: bool) -> Resolved {
    let mut r = Resolved::default();
    for (port, pad) in pads {
        let mut bits = pad.dpad;
        if cfg.stick {
            bits = bits.or(stick_dirs(pad.stick.0, pad.stick.1, cfg.deadzone));
        }
        for (button, action) in map {
            if !pad.pressed.contains(button) {
                continue;
            }
            match action {
                Action::None => {}
                Action::Fire => bits.fire = true,
                Action::Up => bits.up = true,
                Action::Down => bits.down = true,
                Action::Left => bits.left = true,
                Action::Right => bits.right = true,
                Action::Autofire => {
                    r.autofire_held = true;
                    bits.fire |= autofire_phase;
                }
                Action::SwapPorts => r.swap_held = true,
                Action::Key(k) => {
                    r.keys.insert(k.clone());
                }
            }
        }
        if let 1 | 2 = port {
            let i = (*port - 1) as usize;
            r.ports[i] = r.ports[i].or(bits);
        }
    }
    r
}

// ── shared state (`/pad`) ─────────────────────────────────────────────────────

/// A connected pad, as `/pad` lists it.
#[derive(Clone, Debug)]
pub struct PadStatus {
    pub slot: usize,
    pub name: String,
}

/// Settings and status shared by the gamepad thread and the `/pad` verb.
#[derive(Default)]
pub struct PadShared {
    config: Mutex<PadConfig>,
    /// Where `/pad` changes are saved; `None` = not saved (tests, `--no-gamepad`).
    path: Mutex<Option<PathBuf>>,
    pads: Mutex<Vec<PadStatus>>,
    /// "running", or why not.
    state: Mutex<String>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub const HELP: &str = "\
/pad                       connected pads, their ports, the button map
/pad on|off                gamepads drive the C64, or not
/pad swap                  exchange the ports of pads 1 and 2
/pad port <n> 1|2|off      the control port pad <n> drives
/pad map <button> <action> button: a b x y lb rb lt rt start select l3 r3 (or south east …)
                           action: fire up down left right autofire swap none, or a C64
                           key: SPACE RETURN RUN_STOP F1 F3 F5 F7 A … 1 …
/pad stick on|off          the left stick moves the joystick too (the d-pad always does)
/pad deadzone <0.1-0.9>    stick dead zone
/pad autofire <hz>         autofire rate (1-25)
/pad reset                 back to the defaults
Settings are saved to ~/.trx64/gamepad.toml.";

impl PadShared {
    pub fn config(&self) -> PadConfig {
        lock(&self.config).clone()
    }

    fn set_state(&self, s: impl Into<String>) {
        *lock(&self.state) = s.into();
    }

    fn set_pads(&self, pads: Vec<PadStatus>) {
        *lock(&self.pads) = pads;
    }

    /// Read the settings file at `path` (missing = defaults) and save changes there.
    pub fn load(&self, path: PathBuf) -> Result<(), String> {
        let result = match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<PadConfig>(&text) {
                Ok(c) => {
                    *lock(&self.config) = c;
                    Ok(())
                }
                Err(e) => Err(format!("{}: {e} (using defaults)", path.display())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e} (using defaults)", path.display())),
        };
        *lock(&self.path) = Some(path);
        result
    }

    fn save(&self, c: &PadConfig) -> String {
        let Some(path) = lock(&self.path).clone() else {
            return String::new();
        };
        let text = match toml::to_string_pretty(c) {
            Ok(t) => t,
            Err(e) => return format!(" (not saved: {e})"),
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match std::fs::write(&path, text) {
            Ok(()) => String::new(),
            Err(e) => format!(" (not saved to {}: {e})", path.display()),
        }
    }

    /// Change the settings and save them; returns the note from saving.
    pub fn update(&self, f: impl FnOnce(&mut PadConfig)) -> String {
        let c = {
            let mut g = lock(&self.config);
            f(&mut g);
            g.clone()
        };
        self.save(&c)
    }

    /// `/pad …`
    pub fn apply_verb(&self, args: &[&str]) -> Result<String, String> {
        let sub = args.first().map(|s| s.to_ascii_lowercase());
        let note = match sub.as_deref() {
            None | Some("list") | Some("status") => return Ok(self.report()),
            Some("help") | Some("?") => return Ok(HELP.to_string()),
            Some("on") => self.update(|c| c.enabled = true),
            Some("off") => self.update(|c| c.enabled = false),
            Some("swap") => self.update(PadConfig::swap),
            Some("reset") => self.update(|c| *c = PadConfig::default()),
            Some("port") => {
                let n: usize = args
                    .get(1)
                    .and_then(|s| s.parse().ok())
                    .filter(|n| (1..=8).contains(n))
                    .ok_or("pad port <n> 1|2|off — n is the pad's number in /pad (1-8)")?;
                let port = match args.get(2).map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("1") | Some("port1") => 1,
                    Some("2") | Some("port2") => 2,
                    Some("off") | Some("0") | Some("none") => 0,
                    _ => return Err("pad port <n> 1|2|off".into()),
                };
                self.update(|c| {
                    while c.ports.len() < n {
                        c.ports.push(0);
                    }
                    c.ports[n - 1] = port;
                })
            }
            Some("map") => {
                let (Some(b), Some(a)) = (args.get(1), args.get(2)) else {
                    return Err("pad map <button> <action> — see /pad help".into());
                };
                let button = PadButton::parse(b).ok_or_else(|| format!("pad map: no button '{b}' — see /pad help"))?;
                let action = Action::parse(a)?;
                self.update(|c| {
                    if action == Action::None {
                        c.buttons.remove(button.name());
                    } else {
                        c.buttons.insert(button.name().to_string(), action.name());
                    }
                })
            }
            Some("stick") => {
                let on = match args.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("pad stick on|off".into()),
                };
                self.update(|c| c.stick = on)
            }
            Some("deadzone") => {
                let v: f32 = args
                    .get(1)
                    .and_then(|s| s.parse().ok())
                    .filter(|v: &f32| (0.05..=0.95).contains(v))
                    .ok_or("pad deadzone <0.05-0.95>")?;
                self.update(|c| c.deadzone = v)
            }
            Some("autofire") => {
                let v: f32 = args
                    .get(1)
                    .and_then(|s| s.parse().ok())
                    .filter(|v: &f32| (1.0..=25.0).contains(v))
                    .ok_or("pad autofire <hz> (1-25)")?;
                self.update(|c| c.autofire_hz = v)
            }
            Some(other) => return Err(format!("pad: unknown '{other}' — see /pad help")),
        };
        Ok(format!("{}{note}", self.report()))
    }

    /// What `/pad` prints.
    pub fn report(&self) -> String {
        let c = self.config();
        let state = lock(&self.state).clone();
        let pads = lock(&self.pads).clone();
        let mut out = format!(
            "gamepads: {} — {}\n",
            if c.enabled { "on" } else { "OFF" },
            if state.is_empty() { "not started" } else { state.as_str() }
        );
        let port_name = |p: u8| if p == 0 { "not connected".to_string() } else { format!("port {p}") };
        if pads.is_empty() {
            out.push_str("  no pad connected\n");
        }
        for p in &pads {
            out.push_str(&format!("  pad {}: {} → {}\n", p.slot + 1, p.name, port_name(c.port_for(p.slot))));
        }
        out.push_str(&format!(
            "  d-pad{} = joystick; dead zone {:.2}; autofire {:.0} Hz\n  buttons:",
            if c.stick { " + left stick" } else { "" },
            c.deadzone,
            c.autofire_hz
        ));
        for (b, a) in c.mapping() {
            if a != Action::None {
                out.push_str(&format!("\n    {:<7} ({:<22}) {}", b.name(), b.label(), a.name()));
            }
        }
        out
    }
}

// ── the thread ─────────────────────────────────────────────────────────────────

/// Load `~/.trx64/gamepad.toml` and start reading pads for `engine`. The thread ends
/// when the engine quits. `None` when it could not start (the reason is in `/pad`).
pub fn start(engine: Engine) -> Option<JoinHandle<()>> {
    let shared = engine.pads();
    if let Some(home) = trx64_core::user_dir::trx64_home() {
        if let Err(e) = shared.load(home.join("gamepad.toml")) {
            shared.set_state(format!("settings: {e}"));
        }
    }
    let note = engine.clone();
    std::thread::Builder::new()
        .name("gamepads".into())
        .spawn(move || run(engine))
        .map_err(|e| note.pads().set_state(format!("no gamepad thread: {e}")))
        .ok()
}

fn run(engine: Engine) {
    let shared = engine.pads();
    let mut gil = match gilrs::Gilrs::new() {
        Ok(g) => g,
        Err(gilrs::Error::NotImplemented(g)) => {
            shared.set_state("this platform has no gamepad support in gilrs");
            g
        }
        Err(e) => {
            shared.set_state(format!("gamepads unavailable: {e}"));
            return;
        }
    };
    let prev = lock(&shared.state).clone();
    if prev.is_empty() || prev.starts_with("settings") {
        shared.set_state(if prev.is_empty() { "running".to_string() } else { format!("running; {prev}") });
    }

    // Pad numbers: the position in `slots`. A pad keeps its number while connected; a
    // free number goes to the next pad that connects.
    let mut slots: Vec<Option<gilrs::GamepadId>> = Vec::new();
    for (id, _) in gil.gamepads() {
        place(&mut slots, id);
    }
    publish_pads(&shared, &gil, &slots);

    let mut held_keys: BTreeSet<String> = BTreeSet::new();
    let mut swap_was_held = false;
    let mut auto_since: Option<Instant> = None;
    let mut cfg_seen: Option<PadConfig> = None;
    let mut map: Vec<(PadButton, Action)> = Vec::new();

    while !engine.should_quit() {
        let cfg = shared.config();
        if cfg_seen.as_ref() != Some(&cfg) {
            map = cfg.mapping();
            cfg_seen = Some(cfg.clone());
        }
        // Autofire needs a clock between events; otherwise wake for events only (the
        // timeout is just how soon a `/pad` change or a quit is noticed).
        let wait = if auto_since.is_some() { Duration::from_millis(2) } else { Duration::from_millis(50) };
        let mut plugged = false;
        let mut next = gil.next_event_blocking(Some(wait));
        while let Some(ev) = next {
            match ev.event {
                gilrs::EventType::Connected => {
                    place(&mut slots, ev.id);
                    plugged = true;
                }
                gilrs::EventType::Disconnected => {
                    if let Some(s) = slots.iter_mut().find(|s| **s == Some(ev.id)) {
                        *s = None;
                    }
                    plugged = true;
                }
                _ => {}
            }
            next = gil.next_event();
        }
        if plugged {
            publish_pads(&shared, &gil, &slots);
        }

        let inputs: Vec<(u8, PadInput)> = if cfg.enabled {
            slots
                .iter()
                .enumerate()
                .filter_map(|(slot, id)| {
                    let pad = gil.connected_gamepad((*id)?)?;
                    Some((cfg.port_for(slot), read_pad(&pad)))
                })
                .collect()
        } else {
            Vec::new()
        };
        // A new autofire hold has no start yet: its phase is "fire", so the press itself
        // lands at once, and the hold is timed from now.
        let now = Instant::now();
        let phase = auto_since.map_or(true, |t| autofire_on(now - t, cfg.autofire_hz));
        let refs: Vec<(u8, &PadInput)> = inputs.iter().map(|(p, i)| (*p, i)).collect();
        let r = resolve(&refs, &map, &cfg, phase);
        auto_since = if r.autofire_held { auto_since.or(Some(now)) } else { None };

        engine.joy_input(JoySource::Pad, 1, r.ports[0]);
        engine.joy_input(JoySource::Pad, 2, r.ports[1]);
        for k in held_keys.difference(&r.keys) {
            engine.key_up(k);
        }
        for k in r.keys.difference(&held_keys) {
            engine.key_down(k);
        }
        held_keys = r.keys;
        if r.swap_held && !swap_was_held {
            shared.update(PadConfig::swap);
        }
        swap_was_held = r.swap_held;
    }

    // Let go of everything on the way out.
    engine.joy_input(JoySource::Pad, 1, JoyBits::default());
    engine.joy_input(JoySource::Pad, 2, JoyBits::default());
    for k in &held_keys {
        engine.key_up(k);
    }
}

fn place(slots: &mut Vec<Option<gilrs::GamepadId>>, id: gilrs::GamepadId) {
    if slots.contains(&Some(id)) {
        return;
    }
    match slots.iter_mut().find(|s| s.is_none()) {
        Some(s) => *s = Some(id),
        None => slots.push(Some(id)),
    }
}

fn publish_pads(shared: &PadShared, gil: &gilrs::Gilrs, slots: &[Option<gilrs::GamepadId>]) {
    let pads = slots
        .iter()
        .enumerate()
        .filter_map(|(slot, id)| {
            let g = gil.connected_gamepad((*id)?)?;
            Some(PadStatus { slot, name: g.name().to_string() })
        })
        .collect();
    shared.set_pads(pads);
}

fn read_pad(g: &gilrs::Gamepad<'_>) -> PadInput {
    use gilrs::{Axis, Button};
    PadInput {
        dpad: JoyBits {
            up: g.is_pressed(Button::DPadUp),
            down: g.is_pressed(Button::DPadDown),
            left: g.is_pressed(Button::DPadLeft),
            right: g.is_pressed(Button::DPadRight),
            fire: false,
        },
        stick: (g.value(Axis::LeftStickX), g.value(Axis::LeftStickY)),
        pressed: ALL_BUTTONS.iter().copied().filter(|b| g.is_pressed(b.to_gilrs())).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(s: &str) -> JoyBits {
        JoyBits {
            up: s.contains('u'),
            down: s.contains('d'),
            left: s.contains('l'),
            right: s.contains('r'),
            fire: s.contains('f'),
        }
    }

    fn pad(pressed: &[PadButton]) -> PadInput {
        PadInput { pressed: pressed.iter().copied().collect(), ..Default::default() }
    }

    #[test]
    fn stick_is_eight_way_with_a_radial_dead_zone() {
        assert_eq!(stick_dirs(0.2, 0.2, 0.4), bits(""));
        assert_eq!(stick_dirs(1.0, 0.0, 0.4), bits("r"));
        assert_eq!(stick_dirs(0.0, 1.0, 0.4), bits("u"));
        assert_eq!(stick_dirs(-1.0, 0.0, 0.4), bits("l"));
        assert_eq!(stick_dirs(0.0, -1.0, 0.4), bits("d"));
        assert_eq!(stick_dirs(0.7, 0.7, 0.4), bits("ur"));
        assert_eq!(stick_dirs(-0.7, -0.7, 0.4), bits("dl"));
        // Mostly right with a little up is right, not a diagonal.
        assert_eq!(stick_dirs(0.9, 0.3, 0.4), bits("r"));
        // Past the dead zone on the diagonal although neither axis alone is.
        assert_eq!(stick_dirs(0.3, 0.3, 0.4), bits("ur"));
    }

    #[test]
    fn autofire_starts_closed_and_pulses_at_the_rate() {
        let ms = Duration::from_millis;
        assert!(autofire_on(ms(0), 10.0));
        assert!(autofire_on(ms(49), 10.0));
        assert!(!autofire_on(ms(50), 10.0));
        assert!(!autofire_on(ms(99), 10.0));
        assert!(autofire_on(ms(100), 10.0));
        assert!(autofire_on(ms(1234), 0.0));
    }

    #[test]
    fn default_map_fires_jumps_and_types() {
        let cfg = PadConfig::default();
        let map = cfg.mapping();
        let a = PadInput { dpad: bits("l"), ..pad(&[PadButton::South, PadButton::North]) };
        let r = resolve(&[(2, &a)], &map, &cfg, true);
        assert_eq!(r.ports, [bits(""), bits("lf")]);
        assert_eq!(r.keys, BTreeSet::from(["SPACE".to_string()]));
        let b = pad(&[PadButton::East]);
        assert_eq!(resolve(&[(1, &b)], &map, &cfg, true).ports, [bits("u"), bits("")]);
    }

    #[test]
    fn two_pads_on_two_ports_and_an_unconnected_pad() {
        let cfg = PadConfig::default();
        let map = cfg.mapping();
        let p1 = PadInput { dpad: bits("r"), ..pad(&[]) };
        let p2 = pad(&[PadButton::South]);
        let p3 = PadInput { dpad: bits("u"), ..pad(&[PadButton::Start]) };
        let r = resolve(&[(cfg.port_for(0), &p1), (cfg.port_for(1), &p2), (cfg.port_for(2), &p3)], &map, &cfg, true);
        assert_eq!(r.ports, [bits("f"), bits("r")]);
        // A pad on no port still types its keys.
        assert_eq!(r.keys, BTreeSet::from(["RETURN".to_string()]));
    }

    #[test]
    fn autofire_follows_the_phase_and_stick_can_be_off() {
        let mut cfg = PadConfig::default();
        let map = cfg.mapping();
        let p = PadInput { stick: (1.0, 0.0), ..pad(&[PadButton::West]) };
        let on = resolve(&[(2, &p)], &map, &cfg, true);
        let off = resolve(&[(2, &p)], &map, &cfg, false);
        assert!(on.autofire_held && off.autofire_held);
        assert_eq!(on.ports[1], bits("rf"));
        assert_eq!(off.ports[1], bits("r"));
        cfg.stick = false;
        assert_eq!(resolve(&[(2, &p)], &map, &cfg, false).ports[1], bits(""));
    }

    #[test]
    fn actions_and_buttons_parse() {
        assert_eq!(Action::parse("Fire"), Ok(Action::Fire));
        assert_eq!(Action::parse("space"), Ok(Action::Key("SPACE".into())));
        assert_eq!(Action::parse("key:f1"), Ok(Action::Key("F1".into())));
        assert_eq!(Action::parse("runstop"), Ok(Action::Key("RUN_STOP".into())));
        assert_eq!(Action::parse("restore"), Ok(Action::Key("RESTORE".into())));
        assert!(Action::parse("jump").is_err());
        assert_eq!(PadButton::parse("A"), Some(PadButton::South));
        assert_eq!(PadButton::parse("circle"), Some(PadButton::East));
        assert_eq!(PadButton::parse("r2"), Some(PadButton::RightTrigger));
        assert_eq!(PadButton::parse("dpad"), None);
        for b in ALL_BUTTONS {
            assert_eq!(PadButton::parse(b.name()), Some(b));
        }
    }

    #[test]
    fn verbs_change_ports_and_map_without_a_file() {
        let s = PadShared::default();
        s.apply_verb(&["swap"]).unwrap();
        assert_eq!(s.config().ports, vec![1, 2]);
        s.apply_verb(&["port", "3", "2"]).unwrap();
        assert_eq!(s.config().port_for(2), 2);
        s.apply_verb(&["port", "1", "off"]).unwrap();
        assert_eq!(s.config().port_for(0), 0);
        s.apply_verb(&["map", "b", "F7"]).unwrap();
        assert!(s.config().mapping().contains(&(PadButton::East, Action::Key("F7".into()))));
        s.apply_verb(&["map", "b", "none"]).unwrap();
        assert!(s.config().mapping().contains(&(PadButton::East, Action::None)));
        assert!(s.apply_verb(&["map", "b", "jump"]).is_err());
        assert!(s.apply_verb(&["deadzone", "2"]).is_err());
        s.apply_verb(&["reset"]).unwrap();
        assert_eq!(s.config(), PadConfig::default());
    }

    #[test]
    fn settings_round_trip_through_toml_and_fill_gaps_with_defaults() {
        let mut c = PadConfig::default();
        c.autofire_hz = 7.5;
        c.buttons.insert("lb".into(), "swap".into());
        let text = toml::to_string_pretty(&c).unwrap();
        assert_eq!(toml::from_str::<PadConfig>(&text).unwrap(), c);
        let partial: PadConfig = toml::from_str("stick = false\n").unwrap();
        assert!(!partial.stick);
        assert_eq!(partial.ports, vec![2, 1]);
    }

    #[test]
    fn settings_file_is_written_by_verbs_and_read_back() {
        let dir = std::env::temp_dir().join(format!("trx64-pad-test-{}", std::process::id()));
        let path = dir.join("gamepad.toml");
        let s = PadShared::default();
        s.load(path.clone()).unwrap();
        s.apply_verb(&["autofire", "12"]).unwrap();
        let t = PadShared::default();
        t.load(path).unwrap();
        assert_eq!(t.config().autofire_hz, 12.0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
