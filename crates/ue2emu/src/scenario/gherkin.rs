//! The `.feature` notation: C64RE's `parseFeature`, `parseStep` and `parseCheck` (scenario-gherkin.ts at C64RE
//! e6849552) ported rule for rule, with S50's changes: the forms of C64RE's project layer and machine state are refused
//! (D1), the Ultimate's forms are added (D3), and a model other than c64-pal / c64-ntsc is refused (D4).
//! Spec: docs/specs/S50-feature-scenarios.md; usage: docs/status/scenarios.md.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

/// Compile a regex once.
macro_rules! re {
    ($pat:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).expect("a valid regex"));
        &*RE
    }};
}

/// The longest window a probe takes, and the most bytes it samples per frame (C64RE Spec 899).
pub const MAX_WINDOW_FRAMES: u64 = 50_000;
pub const MAX_PROBE_BYTES: usize = 256;
const MAX_RASTER_LINE: u64 = 1023;
const CHECK_LENSES: [&str; 5] = ["cpu", "ram", "io", "rom", "cart"];
const JOY_DIRECTIONS: [&str; 5] = ["up", "down", "left", "right", "fire"];
/// The models the firmware's System Mode can be set to (S50 D4).
pub const MODELS: [&str; 2] = ["c64-pal", "c64-ntsc"];
/// The rocker's gestures (S42, S50 D3).
pub const ROCKER_GESTURES: [&str; 4] = ["up", "up-long", "down", "down-long"];

/// C64RE's key names (src/input/keymap.ts `C64_KEY_NAMES`): the matrix's own, plus RESTORE.
pub const C64_KEY_NAMES: [&str; 65] = [
    "RUN_STOP", "Q", "C_EQ", "SPACE", "2", "CTRL", "LARROW", "1", "/", "UP_ARROW", "=", "R_SHIFT", "HOME", ";", "*",
    "POUND", ",", "@", ":", ".", "-", "L", "P", "+", "N", "O", "K", "M", "0", "J", "I", "9", "V", "U", "H", "B", "8",
    "G", "Y", "7", "X", "T", "F", "C", "6", "D", "R", "5", "L_SHIFT", "E", "S", "Z", "4", "A", "W", "3", "CRSR_DN",
    "F5", "F3", "F1", "F7", "CRSR_RT", "RETURN", "DEL", "RESTORE",
];

/// `{NAME}` tokens in a typed string (C64RE `KEY_TOKENS`).
pub const KEY_TOKENS: [(&str, &str); 4] = [("RETURN", "\r"), ("QUOTE", "\""), ("SPACE", " "), ("CLEAR", "")];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    Cpu,
    Ram,
    Io,
    Rom,
    Cart,
}

impl Lens {
    fn by_name(name: &str) -> Option<Lens> {
        Some(match name {
            "cpu" => Lens::Cpu,
            "ram" => Lens::Ram,
            "io" => Lens::Io,
            "rom" => Lens::Rom,
            "cart" => Lens::Cart,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Lens::Cpu => "cpu",
            Lens::Ram => "ram",
            Lens::Io => "io",
            Lens::Rom => "rom",
            Lens::Cart => "cart",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Is,
    IsNot,
    OneOf,
}

impl Op {
    fn name(self) -> &'static str {
        match self {
            Op::Is => "is",
            Op::IsNot => "isNot",
            Op::OneOf => "oneOf",
        }
    }
}

/// `… throughout the next N frames [at raster line L]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub frames: u64,
    pub line: Option<u64>,
}

/// A `Then` the machine decides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Memory { address: u16, lens: Lens, op: Op, values: Vec<u8>, window: Option<Window> },
    Pc { address: u16 },
    ScreenShows { needle: String },
    /// S50 D3: the overlay's text (`render::text_dump`).
    MenuShows { needle: String },
    /// S50 D3: the firmware console since power-on.
    ConsoleShows { needle: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Predicate {
    DriveIdle,
    ScreenStill { frames: u64 },
    Pc { address: u16 },
    ScreenShows { needle: String },
    RegionShows { region: String, needle: String },
    RegionChanges { region: String },
    MemoryIs { address: u16, value: u8 },
    /// S50 D3.
    MenuShows { needle: String },
    /// S50 D3.
    ConsoleShows { needle: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Frames,
    Cycles,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeriesRead {
    pub addr: u16,
    pub len: usize,
    pub lens: Lens,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepKind {
    Wait { count: u64, unit: Unit },
    /// `keys` is the text with its `{TOKEN}`s decoded.
    Type { keys: String },
    Key { keys: Vec<String>, frames: u64 },
    KeyDown { keys: Vec<String> },
    KeyUp { keys: Vec<String> },
    JoystickDown { port: u8, directions: Vec<String> },
    JoystickUp { port: u8 },
    Joystick { port: u8, directions: Vec<String>, frames: u64 },
    WaitUntil { predicate: Predicate, timeout_frames: u64 },
    Capture { label: String },
    Insert { path: String },
    Model { model: String },
    Series { reads: Vec<SeriesRead>, every_frames: u64, frames: u64, line: Option<u64> },
    /// S50 D3: `I press the menu button`.
    MenuButton,
    /// S50 D3: `I use the rocker "up"`.
    Rocker { gesture: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub kind: StepKind,
    pub text: String,
}

impl Step {
    /// Whether the step presses or releases something (C64RE's input steps, and the Ultimate's).
    pub fn is_input(&self) -> bool {
        matches!(
            self.kind,
            StepKind::Type { .. }
                | StepKind::Key { .. }
                | StepKind::KeyDown { .. }
                | StepKind::KeyUp { .. }
                | StepKind::Joystick { .. }
                | StepKind::JoystickDown { .. }
                | StepKind::JoystickUp { .. }
                | StepKind::MenuButton
                | StepKind::Rocker { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Criterion {
    pub text: String,
    pub check: Option<Check>,
    pub line: usize,
    /// How many steps come before it: it is decided where the last of them ended.
    pub after_steps: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Medium { path: String },
    Bare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub col: u32,
    pub row: u32,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionDef {
    pub name: String,
    pub rect: Rect,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scenario {
    pub name: String,
    pub targets: Vec<String>,
    pub origin: Origin,
    pub steps: Vec<Step>,
    pub step_lines: Vec<usize>,
    pub regions: Vec<RegionDef>,
    pub criteria: Vec<Criterion>,
    pub mask: Vec<String>,
    pub model: Option<String>,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub line: usize,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParseResult {
    pub scenarios: Vec<Scenario>,
    pub issues: Vec<Issue>,
}

type Parsed<T> = Result<T, String>;

/// `$hex`, `0xhex` or decimal (C64RE `checkNumber`); a number too large for u64 is u64::MAX, larger than any limit.
fn check_number(tok: &str) -> Option<u64> {
    let t = tok.trim();
    let big = |r: Result<u64, std::num::ParseIntError>| {
        Some(r.unwrap_or(u64::MAX))
    };
    if re!(r"(?i)^\$[0-9a-f]+$").is_match(t) {
        return big(u64::from_str_radix(&t[1..], 16));
    }
    if re!(r"(?i)^0x[0-9a-f]+$").is_match(t) {
        return big(u64::from_str_radix(&t[2..], 16));
    }
    if re!(r"^[0-9]+$").is_match(t) {
        return big(t.parse());
    }
    None
}

/// The first `$XXXX` or `0xXXXX` in a text (C64RE `parseAddress`).
fn parse_address(text: &str) -> Option<u64> {
    let m = re!(r"\$([0-9a-fA-F]{1,4})\b").captures(text).or_else(|| re!(r"\b0x([0-9a-fA-F]{1,4})\b").captures(text))?;
    u64::from_str_radix(&m[1], 16).ok()
}

/// Digits with `_` separators, as `Number(s.replace(/_/g, ""))`: an empty string is 0.
fn underscored(s: &str) -> u64 {
    let d: String = s.chars().filter(|&c| c != '_').collect();
    if d.is_empty() {
        0
    } else {
        d.parse().unwrap_or(u64::MAX)
    }
}

fn number(s: &str) -> u64 {
    s.parse().unwrap_or(u64::MAX)
}

/// A criterion, parsed: a check, an error, or prose (None).
pub fn parse_check(text: &str) -> Option<Parsed<Check>> {
    let whole = text.trim();
    let suffix = re!(
        r"(?i)\s+(?:throughout the next|at every frame for)\s+([0-9_]+)\s*frames?(?:\s+at raster line\s+([0-9]+))?\s*$"
    );
    if let Some(win) = suffix.captures(whole) {
        let frames = underscored(&win[1]);
        let line = win.get(2).map(|m| number(m.as_str()));
        let start = win.get(0).map_or(0, |m| m.start());
        let base = match parse_check(whole[..start].trim())? {
            Err(e) => return Some(Err(e)),
            Ok(c) => c,
        };
        let Check::Memory { address, lens, op, values, .. } = base else {
            return Some(Err(format!(
                "\"{whole}\": a window is for a memory check — \"$ADDR is $VV throughout the next N frames\". The CPU \
                 position and the screen are decided where the step before them ended"
            )));
        };
        if !(1..=MAX_WINDOW_FRAMES).contains(&frames) {
            return Some(Err(format!("\"{whole}\": a window is 1 to {MAX_WINDOW_FRAMES} frames")));
        }
        if let Some(l) = line.filter(|&l| l > MAX_RASTER_LINE) {
            return Some(Err(format!("\"{whole}\": raster line {l} is not a line of any C64")));
        }
        let bytes = if op == Op::Is { values.len() } else { 1 };
        if bytes > MAX_PROBE_BYTES {
            return Some(Err(format!("\"{whole}\": a window samples at most {MAX_PROBE_BYTES} bytes per frame")));
        }
        return Some(Ok(Check::Memory { address, lens, op, values, window: Some(Window { frames, line }) }));
    }
    if re!(r"(?i)^\$[0-9a-f]").is_match(whole) && re!(r"(?i)\bthroughout\b|\bat every frame\b").is_match(whole) {
        return Some(Err(format!(
            "\"{whole}\": a window is \"$ADDR is $VV throughout the next N frames\" or \"$ADDR is $VV at every frame \
             for N frames\", optionally followed by \"at raster line L\""
        )));
    }
    parse_check_here(whole)
}

fn parse_check_here(t: &str) -> Option<Parsed<Check>> {
    if let Some(pc) = re!(r"(?i)^the CPU is at\s+(\S+)$").captures(t) {
        return Some(match check_number(&pc[1]).filter(|&a| a <= 0xffff) {
            None => Err(format!("\"{t}\": {} is not an address", &pc[1])),
            Some(a) => Ok(Check::Pc { address: a as u16 }),
        });
    }
    if re!(r"(?i)^the CPU is at\b").is_match(t) {
        return Some(Err(format!("\"{t}\": the CPU is at $XXXX")));
    }
    if let Some(shows) = re!(r#"(?i)^the screen shows\s+"([^"]*)"$"#).captures(t) {
        if shows[1].trim().is_empty() {
            return Some(Err(format!("\"{t}\": nothing to look for")));
        }
        return Some(Ok(Check::ScreenShows { needle: shows[1].to_string() }));
    }
    // S50 D3: the Ultimate's text, where C64RE would read an unchecked criterion.
    for (pat, menu) in [(re!(r#"(?i)^the menu shows\s+"([^"]*)"$"#), true), (re!(r#"(?i)^the console shows\s+"([^"]*)"$"#), false)] {
        if let Some(shows) = pat.captures(t) {
            if shows[1].trim().is_empty() {
                return Some(Err(format!("\"{t}\": nothing to look for")));
            }
            let needle = shows[1].to_string();
            return Some(Ok(if menu { Check::MenuShows { needle } } else { Check::ConsoleShows { needle } }));
        }
    }
    if !re!(r"(?i)^\$[0-9a-f]").is_match(t) {
        return None;
    }
    let form = format!(
        "\"{t}\": a memory check is \"$ADDR is $VV\", \"$ADDR is $VV $WW …\", \"$ADDR is not $VV\" or \"$ADDR is one \
         of $VV, $WW\", with an optional @lens after the address ({})",
        CHECK_LENSES.join(", ")
    );
    let Some(mem) = re!(r"(?i)^(\$[0-9a-f]+)(?:@([a-z]+))?\s+is\s+(not\s+|one\s+of\s+)?(.+)$").captures(t) else {
        return Some(Err(form));
    };
    let Some(address) = check_number(&mem[1]).filter(|&a| a <= 0xffff) else {
        return Some(Err(format!("\"{t}\": {} is not an address", &mem[1])));
    };
    let lens_name = mem.get(2).map_or("cpu".to_string(), |m| m.as_str().to_lowercase());
    let Some(lens) = Lens::by_name(&lens_name) else {
        return Some(Err(format!("\"{t}\": {} is not a lens ({})", &mem[2], CHECK_LENSES.join(", "))));
    };
    let op = match mem.get(3) {
        None => Op::Is,
        Some(m) if m.as_str().to_lowercase().starts_with("not") => Op::IsNot,
        Some(_) => Op::OneOf,
    };
    let rest = &mem[4];
    let toks: Vec<&str> = if op == Op::OneOf { rest.split(',').collect() } else { split_ws(rest.trim()) };
    if !re!(r"[$0-9]").is_match(rest) {
        return None;
    }
    let mut values = Vec::new();
    for tok in &toks {
        match check_number(tok).filter(|&v| v <= 0xff) {
            Some(v) => values.push(v as u8),
            None => return Some(Err(format!("\"{t}\": {} is not a byte", tok.trim()))),
        }
    }
    if op == Op::IsNot && values.len() != 1 {
        return Some(Err(format!("\"{t}\": \"is not\" takes one byte — use \"is one of\" for a set")));
    }
    if op == Op::Is && address + values.len() as u64 > 0x10000 {
        return Some(Err(format!("\"{t}\": runs past $FFFF")));
    }
    Some(Ok(Check::Memory { address: address as u16, lens, op, values, window: None }))
}

/// `s.split(/\s+/)` on a trimmed string: an empty string is one empty token.
fn split_ws(s: &str) -> Vec<&str> {
    if s.is_empty() {
        vec![""]
    } else {
        re!(r"\s+").split(s).collect()
    }
}

/// `ADDRESS[:LENGTH][@lens]` of a series.
pub fn parse_series_read(spec: &str) -> Parsed<SeriesRead> {
    let t = spec.trim();
    let form = format!(
        "\"{spec}\": a series read is ADDRESS[:LENGTH][@lens], e.g. \"$D01C:1@io\" (length in decimal, or $hex; lens {})",
        CHECK_LENSES.join(", ")
    );
    let m = re!(r"(?i)^(\$[0-9a-f]+|0x[0-9a-f]+)(?::(\$[0-9a-f]+|[0-9]+))?(?:@([a-z]+))?$").captures(t).ok_or(form)?;
    let addr = check_number(&m[1]).filter(|&a| a <= 0xffff).ok_or_else(|| format!("\"{spec}\": {} is not an address", &m[1]))?;
    let len = match m.get(2) {
        None => 1,
        Some(l) => check_number(l.as_str())
            .filter(|&n| n >= 1)
            .ok_or_else(|| format!("\"{spec}\": {} is not a length", l.as_str()))?,
    };
    if len > MAX_PROBE_BYTES as u64 {
        return Err(format!("\"{spec}\": {len} bytes — a series samples at most {MAX_PROBE_BYTES} bytes per frame"));
    }
    if addr + len > 0x10000 {
        return Err(format!("\"{spec}\": runs past $FFFF"));
    }
    let lens_name = m.get(3).map_or("cpu".to_string(), |l| l.as_str().to_lowercase());
    let lens = Lens::by_name(&lens_name)
        .ok_or_else(|| format!("\"{spec}\": {} is not a lens ({})", &m[3], CHECK_LENSES.join(", ")))?;
    Ok(SeriesRead { addr: addr as u16, len: len as usize, lens, label: t.to_string() })
}

pub fn parse_series_reads(specs: &[String]) -> Parsed<Vec<SeriesRead>> {
    if specs.is_empty() {
        return Err("a series names at least one address".into());
    }
    let reads = specs.iter().map(|s| parse_series_read(s)).collect::<Parsed<Vec<_>>>()?;
    let total: usize = reads.iter().map(|r| r.len).sum();
    if total > MAX_PROBE_BYTES {
        return Err(format!("a series samples {total} bytes per frame, {MAX_PROBE_BYTES} is the most"));
    }
    Ok(reads)
}

/// Replace `{NAME}` tokens; an unknown one stays as written.
pub fn decode_keys(text: &str) -> String {
    re!(r"(?i)\{([A-Z_]+)\}")
        .replace_all(text, |c: &regex::Captures| {
            let name = c[1].to_uppercase();
            KEY_TOKENS.iter().find(|(k, _)| *k == name).map_or(c[0].to_string(), |(_, v)| v.to_string())
        })
        .into_owned()
}

fn key_names(line: &str, list: &str) -> Parsed<Vec<String>> {
    let names: Vec<String> =
        re!(r"\s*[+,]\s*").split(list).map(|k| k.trim().to_uppercase()).filter(|k| !k.is_empty()).collect();
    if names.is_empty() {
        return Err(format!("\"{line}\": no key named"));
    }
    let bad: Vec<&str> = names.iter().map(String::as_str).filter(|k| !C64_KEY_NAMES.contains(k)).collect();
    if !bad.is_empty() {
        return Err(format!(
            "\"{line}\": {} is not a C64 key. Names are the matrix's own — letters and digits as themselves, plus \
             SPACE, RETURN, RUN_STOP, L_SHIFT, R_SHIFT, CTRL, C_EQ, HOME, DEL, F1/F3/F5/F7, CRSR_RT, CRSR_DN, LARROW, \
             UP_ARROW, POUND, RESTORE",
            bad.join(", ")
        ));
    }
    Ok(names)
}

fn joy_directions(line: &str, list: &str) -> Parsed<Vec<String>> {
    let lower = list.to_lowercase();
    let dirs: Vec<String> =
        re!(r"\s*(?:,|and|\+)\s*").split(&lower).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).collect();
    if dirs.is_empty() {
        return Err(format!("\"{line}\": no direction named ({})", JOY_DIRECTIONS.join(", ")));
    }
    let bad: Vec<&str> = dirs.iter().map(String::as_str).filter(|d| !JOY_DIRECTIONS.contains(d)).collect();
    if !bad.is_empty() {
        return Err(format!("\"{line}\": {} is not a direction ({})", bad.join(", "), JOY_DIRECTIONS.join(", ")));
    }
    Ok(dirs)
}

/// S50 D1: a form of C64RE's that ue2emu does not build.
fn c64re_only(line: &str, what: &str) -> String {
    format!("\"{line}\": {what} is C64RE's — ue2emu does not build it (docs/specs/S50-feature-scenarios.md D1)")
}

/// S50 D4: only the models the firmware's System Mode can be set to.
fn model_refusal(line: &str, model: &str) -> Option<String> {
    let lower = model.to_lowercase();
    (!MODELS.contains(&lower.as_str())).then(|| {
        format!(
            "\"{line}\": {model} is not a model ue2emu sets — the firmware's System Mode is set to c64-pal or \
             c64-ntsc; PAL-60 and NTSC-50 are a .cfg's (docs/specs/S50-feature-scenarios.md D4)"
        )
    })
}

/// One driven step: a step, an error, or not a step at all (None).
pub fn parse_step(text: &str) -> Option<Parsed<Step>> {
    let t = text.trim();
    let step = |kind: StepKind| Some(Ok(Step { kind, text: t.to_string() }));
    if let Some(w) = re!(r"(?i)^I wait\s+([0-9_]+)\s*(frames?|cycles?)$").captures(t) {
        let n = underscored(&w[1]);
        if n == 0 {
            return Some(Err(format!("\"{t}\": a wait must be positive")));
        }
        let unit = if w[2].to_lowercase().starts_with("cycle") { Unit::Cycles } else { Unit::Frames };
        return step(StepKind::Wait { count: n, unit });
    }
    if let Some(ty) = re!(r#"(?i)^I type\s+"(.*)"$"#).captures(t) {
        return step(StepKind::Type { keys: decode_keys(&ty[1]) });
    }
    if let Some(k) = re!(r#"(?i)^I hold the keys?\s+"([^"]*)"\s+for\s+([0-9]+)\s*frames?$"#).captures(t) {
        let keys = match key_names(t, &k[1]) {
            Ok(k) => k,
            Err(e) => return Some(Err(e)),
        };
        let frames = number(&k[2]);
        if frames < 1 {
            return Some(Err(format!(
                "\"{t}\": a press must last at least one frame — a title that scans the keyboard itself does it once \
                 per frame, so a shorter press is never seen"
            )));
        }
        return step(StepKind::Key { keys, frames });
    }
    if let Some(k) = re!(r#"(?i)^I start holding the keys?\s+"([^"]*)"$"#).captures(t) {
        return Some(key_names(t, &k[1]).map(|keys| Step { kind: StepKind::KeyDown { keys }, text: t.into() }));
    }
    if let Some(k) = re!(r#"(?i)^I release the keys?\s+"([^"]*)"$"#).captures(t) {
        return Some(key_names(t, &k[1]).map(|keys| Step { kind: StepKind::KeyUp { keys }, text: t.into() }));
    }
    if let Some(j) = re!(r"(?i)^I start holding joystick\s+([12])\s+(.+)$").captures(t) {
        if !re!(r"(?i)\bfor\s+[0-9]+\s*frames?$").is_match(&j[2]) {
            let port = number(&j[1]) as u8;
            return Some(
                joy_directions(t, &j[2])
                    .map(|directions| Step { kind: StepKind::JoystickDown { port, directions }, text: t.into() }),
            );
        }
    }
    if let Some(j) = re!(r"(?i)^I release joystick\s+([12])$").captures(t) {
        return step(StepKind::JoystickUp { port: number(&j[1]) as u8 });
    }
    if re!(r"(?i)^I start holding\b").is_match(t) {
        return Some(Err(format!(
            "\"{t}\": a start names what is held and nothing else — its end is its own line. `I start holding \
             joystick 2 right` … `I release joystick 2`, or `I start holding the key \"SPACE\"` … `I release the key \
             \"SPACE\"`. A press with nothing happening during it is `I hold … for N frames`"
        )));
    }
    if re!(r"(?i)^I release\b").is_match(t) {
        return Some(Err(format!(
            "\"{t}\": a release names what it lets go — `I release joystick 2` or `I release the key \"SPACE\"`"
        )));
    }
    if re!(r"(?i)^I hold the keys?\b").is_match(t) {
        return Some(Err(format!(
            "\"{t}\": a held key states the key and how long it is HELD — e.g. `I hold the key \"SPACE\" for 3 frames`"
        )));
    }
    if let Some(j) = re!(r"(?i)^I hold joystick\s+([12])\s+(.+?)\s+for\s+([0-9]+)\s*frames?$").captures(t) {
        let directions = match joy_directions(t, &j[2]) {
            Ok(d) => d,
            Err(e) => return Some(Err(e)),
        };
        let frames = number(&j[3]);
        if frames < 1 {
            return Some(Err(format!(
                "\"{t}\": a press must last at least one frame — a C64 samples the stick once per frame, so a shorter \
                 press is never seen"
            )));
        }
        return step(StepKind::Joystick { port: number(&j[1]) as u8, directions, frames });
    }
    if re!(r"(?i)^I hold joystick\b").is_match(t) {
        return Some(Err(format!(
            "\"{t}\": a press states its port, its directions and how long it is HELD — e.g. `I hold joystick 2 down \
             and fire for 3 frames`"
        )));
    }
    if let Some(u) = re!(r"(?i)^I wait until\s+(.+?)\s+within\s+([0-9]+)\s*frames?$").captures(t) {
        let timeout_frames = number(&u[2]);
        if timeout_frames < 1 {
            return Some(Err(format!("\"{t}\": the timeout must be at least one frame")));
        }
        return Some(parse_predicate(t, u[1].trim()).map(|predicate| Step {
            kind: StepKind::WaitUntil { predicate, timeout_frames },
            text: t.into(),
        }));
    }
    if re!(r"(?i)^I wait until\b").is_match(t) {
        return Some(Err(format!("\"{t}\": needs \"within N frames\" — a predicate that never fires must fail, not hang")));
    }
    if let Some(i) = re!(
        r#"(?i)^I (?:insert|swap in|turn to)(?:\s+the)?\s+(?:disk|cart|cartridge|image|medium|side)\s+"([^"]+)"$"#
    )
    .captures(t)
    {
        return step(StepKind::Insert { path: i[1].to_string() });
    }
    if re!(r"(?i)^I (?:insert|swap)\b").is_match(t) {
        return Some(Err(format!("\"{t}\": an insert needs a quoted medium")));
    }
    if let Some(sw) = re!(r"(?i)^the machine switches to\s+([A-Za-z0-9][A-Za-z0-9-]*)$").captures(t) {
        if let Some(e) = model_refusal(t, &sw[1]) {
            return Some(Err(e));
        }
        return step(StepKind::Model { model: sw[1].to_string() });
    }
    if re!(r"(?i)^the machine switches\b").is_match(t) {
        return Some(Err(format!("\"{t}\": a switch names the model — e.g. `the machine switches to c64-ntsc`")));
    }
    if let Some(s) = re!(
        r"(?i)^I read the series\s+(.+?)\s+every\s+(frame|[0-9_]+\s*frames?)\s+for\s+([0-9_]+)\s*frames?(?:\s+at raster line\s+([0-9]+))?$"
    )
    .captures(t)
    {
        return Some(parse_series(t, &s));
    }
    if re!(r"(?i)^I read the series\b").is_match(t) {
        return Some(Err(format!(
            "\"{t}\": a series is I read the series \"$D01C:1@io\", \"$D029@io\" every frame for 600 frames — \
             optionally \"at raster line 250\""
        )));
    }
    if re!(r"(?i)^I set the anchor\b").is_match(t) {
        return Some(Err(c64re_only(t, "an anchor (a snapshot of the machine)")));
    }
    if let Some(c) = re!(r#"(?i)^I capture\s+"([^"]*)"$"#).captures(t) {
        let label = c[1].trim();
        return step(StepKind::Capture { label: if label.is_empty() { "shot".into() } else { label.into() } });
    }
    if re!(r"(?i)^I capture\b").is_match(t) {
        return Some(Err(format!("\"{t}\": a capture needs a quoted label")));
    }
    // S50 D3: the Ultimate's buttons.
    if re!(r"(?i)^I press the menu button$").is_match(t) {
        return step(StepKind::MenuButton);
    }
    if let Some(r) = re!(r#"(?i)^I use the rocker\s+"([^"]*)"$"#).captures(t) {
        let gesture = r[1].trim().to_lowercase();
        if !ROCKER_GESTURES.contains(&gesture.as_str()) {
            return Some(Err(format!("\"{t}\": the rocker's gestures are {}", ROCKER_GESTURES.join(", "))));
        }
        return step(StepKind::Rocker { gesture });
    }
    if re!(r"(?i)^I (?:use the rocker|press the menu)\b").is_match(t) {
        return Some(Err(format!(
            "\"{t}\": the Ultimate's buttons are `I press the menu button` and `I use the rocker \"up\"` (up, \
             up-long, down, down-long)"
        )));
    }
    None
}

fn parse_predicate(t: &str, what: &str) -> Parsed<Predicate> {
    if re!(r"(?i)^the drive is idle$").is_match(what) {
        return Ok(Predicate::DriveIdle);
    }
    if let Some(s) = re!(r"(?i)^the screen is still for\s+([0-9]+)\s*frames?$").captures(what) {
        return Ok(Predicate::ScreenStill { frames: number(&s[1]) });
    }
    if let Some(pc) = re!(r"(?i)^the CPU reaches\s+(.+)$").captures(what) {
        return parse_address(&pc[1])
            .map(|a| Predicate::Pc { address: a as u16 })
            .ok_or_else(|| format!("\"{t}\": {} is not an address", &pc[1]));
    }
    if let Some(s) = re!(r#"(?i)^the screen shows\s+"([^"]*)"$"#).captures(what) {
        if s[1].trim().is_empty() {
            return Err(format!("\"{t}\": nothing to look for"));
        }
        return Ok(Predicate::ScreenShows { needle: s[1].to_string() });
    }
    if let Some(s) = re!(r#"(?i)^"([^"]+)"\s+shows\s+"([^"]*)"$"#).captures(what) {
        if s[2].trim().is_empty() {
            return Err(format!("\"{t}\": nothing to look for"));
        }
        return Ok(Predicate::RegionShows { region: s[1].to_string(), needle: s[2].to_string() });
    }
    if let Some(s) = re!(r#"(?i)^"([^"]+)"\s+changes$"#).captures(what) {
        return Ok(Predicate::RegionChanges { region: s[1].to_string() });
    }
    if let Some(m) = re!(r"(?i)^(\$[0-9a-f]+|[0-9]+)\s+is\s+(\$[0-9a-f]+|[0-9]+)$").captures(what) {
        let addr = parse_address(&m[1]).ok_or_else(|| format!("\"{t}\": {} is not an address", &m[1]))?;
        let val = parse_address(&m[2]).filter(|&v| v <= 0xff).ok_or_else(|| format!("\"{t}\": {} is not a byte", &m[2]))?;
        return Ok(Predicate::MemoryIs { address: addr as u16, value: val as u8 });
    }
    // S50 D3.
    if let Some(s) = re!(r#"(?i)^the (menu|console) shows\s+"([^"]*)"$"#).captures(what) {
        if s[2].trim().is_empty() {
            return Err(format!("\"{t}\": nothing to look for"));
        }
        let needle = s[2].to_string();
        return Ok(if s[1].eq_ignore_ascii_case("menu") {
            Predicate::MenuShows { needle }
        } else {
            Predicate::ConsoleShows { needle }
        });
    }
    Err(format!(
        "\"{t}\": understood predicates are \"the drive is idle\", \"the screen is still for N frames\", \"the CPU \
         reaches $XXXX\", \"the screen shows \"TEXT\"\", \"\"region\" shows \"TEXT\"\", \"\"region\" changes\", \
         \"$XXXX is $YY\"; and the Ultimate's \"the menu shows \"TEXT\"\", \"the console shows \"TEXT\"\""
    ))
}

fn parse_series(t: &str, s: &regex::Captures) -> Parsed<Step> {
    let quoted: Vec<String> = re!(r#""([^"]*)""#).captures_iter(&s[1]).map(|q| q[1].to_string()).collect();
    let without = re!(r#""[^"]*""#).replace_all(&s[1], "");
    let rest = re!(r"(?i)\s*(?:,|and)\s*").replace_all(&without, "");
    if quoted.is_empty() || !rest.trim().is_empty() {
        return Err(format!(
            "\"{t}\": a series names its reads in quotes — I read the series \"$D01C:1@io\", \"$D029@io\" every frame \
             for 600 frames"
        ));
    }
    let reads = parse_series_reads(&quoted)?;
    let every = if s[2].eq_ignore_ascii_case("frame") {
        1
    } else {
        let d: String = s[2].chars().filter(char::is_ascii_digit).collect();
        if d.is_empty() {
            0
        } else {
            d.parse().unwrap_or(u64::MAX)
        }
    };
    let frames = underscored(&s[3]);
    if every < 1 {
        return Err(format!("\"{t}\": every N frames is at least 1"));
    }
    if !(1..=MAX_WINDOW_FRAMES).contains(&frames) {
        return Err(format!("\"{t}\": a window is 1 to {MAX_WINDOW_FRAMES} frames"));
    }
    if every > frames {
        return Err(format!("\"{t}\": every {every} frames is longer than the {frames}-frame window"));
    }
    let line = s.get(4).map(|m| number(m.as_str()));
    if let Some(l) = line.filter(|&l| l > MAX_RASTER_LINE) {
        return Err(format!("\"{t}\": raster line {l} is not a line of any C64"));
    }
    Ok(Step { kind: StepKind::Series { reads, every_frames: every, frames, line }, text: t.into() })
}

/// Every `I start holding …` has its `I release …`, and nothing is started twice (C64RE `holdIssues`); `index` is
/// the step's position.
pub fn hold_issues(steps: &[Step]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    // Insertion-ordered maps, as JavaScript's Map.
    let mut keys: Vec<(String, usize)> = Vec::new();
    let mut ports: Vec<(u8, usize)> = Vec::new();
    let held_by = |i: usize| format!("`{}`", steps[i].text);
    for (i, s) in steps.iter().enumerate() {
        match &s.kind {
            StepKind::KeyDown { keys: ks } => {
                for k in ks {
                    match keys.iter().find(|(n, _)| n == k) {
                        Some(&(_, at)) => out.push((
                            i,
                            format!("\"{}\": the key {k} is already held since {} — release it first", s.text, held_by(at)),
                        )),
                        None => keys.push((k.clone(), i)),
                    }
                }
            }
            StepKind::KeyUp { keys: ks } => {
                for k in ks {
                    match keys.iter().position(|(n, _)| n == k) {
                        Some(p) => {
                            keys.remove(p);
                        }
                        None => out.push((
                            i,
                            format!(
                                "\"{}\": the key {k} is not held — no `I start holding the key \"{k}\"` comes before it",
                                s.text
                            ),
                        )),
                    }
                }
            }
            StepKind::Key { keys: ks, .. } => {
                for k in ks {
                    if let Some(&(_, at)) = keys.iter().find(|(n, _)| n == k) {
                        out.push((
                            i,
                            format!(
                                "\"{}\": the key {k} is already held since {} — this would let it go before its release",
                                s.text,
                                held_by(at)
                            ),
                        ));
                    }
                }
            }
            StepKind::JoystickDown { port, .. } => match ports.iter().find(|(p, _)| p == port) {
                Some(&(_, at)) => out.push((
                    i,
                    format!(
                        "\"{}\": joystick {port} is already held since {} — release it first (to move the stick, \
                         release it and start holding the new directions)",
                        s.text,
                        held_by(at)
                    ),
                )),
                None => ports.push((*port, i)),
            },
            StepKind::JoystickUp { port } => match ports.iter().position(|(p, _)| p == port) {
                Some(p) => {
                    ports.remove(p);
                }
                None => out.push((
                    i,
                    format!(
                        "\"{}\": joystick {port} is not held — no `I start holding joystick {port} …` comes before it",
                        s.text
                    ),
                )),
            },
            StepKind::Joystick { port, .. } => {
                if let Some(&(_, at)) = ports.iter().find(|(p, _)| p == port) {
                    out.push((
                        i,
                        format!(
                            "\"{}\": joystick {port} is already held since {} — this would let it go before its release",
                            s.text,
                            held_by(at)
                        ),
                    ));
                }
            }
            _ => {}
        }
    }
    for (k, i) in keys {
        out.push((
            i,
            format!(
                "\"{}\": the key {k} is held and never released — a press states its end: add `I release the key \
                 \"{k}\"` where it is let go",
                steps[i].text
            ),
        ));
    }
    for (p, i) in ports {
        out.push((
            i,
            format!(
                "\"{}\": joystick {p} is held and never released — a press states its end: add `I release joystick \
                 {p}` where it is let go",
                steps[i].text
            ),
        ));
    }
    out.sort_by_key(|(i, _)| *i);
    out
}

/// A `#` outside double quotes starts a comment; the text before it, trimmed at the end.
pub fn strip_trailing_comment(line: &str) -> &str {
    let mut in_quote = false;
    for (i, c) in line.char_indices() {
        if c == '"' {
            in_quote = !in_quote;
        } else if c == '#' && !in_quote {
            return line[..i].trim_end();
        }
    }
    line
}

#[derive(Default)]
struct Current {
    name: String,
    targets: Vec<String>,
    origin: Option<Origin>,
    steps: Vec<Step>,
    step_lines: Vec<usize>,
    regions: Vec<RegionDef>,
    criteria: Vec<Criterion>,
    mask: Vec<String>,
    model: Option<String>,
    line: usize,
}

/// Parse a `.feature` file.
pub fn parse_feature(source: &str) -> ParseResult {
    let mut out = ParseResult::default();
    let mut cur: Option<Current> = None;
    let (mut pending_targets, mut pending_mask, mut pending_model) = (Vec::new(), Vec::new(), None::<String>);
    let mut body_started = false;
    let flush = |cur: &mut Option<Current>, out: &mut ParseResult| {
        let Some(c) = cur.take() else { return };
        for (index, message) in hold_issues(&c.steps) {
            out.issues.push(Issue { line: c.step_lines.get(index).copied().unwrap_or(c.line), message });
        }
        let Some(origin) = c.origin else {
            out.issues.push(Issue {
                line: c.line,
                message: format!(
                    "scenario \"{}\": no Given — every scenario starts from a mark, a medium, or a bare machine",
                    c.name
                ),
            });
            return;
        };
        if c.steps.is_empty() {
            out.issues.push(Issue { line: c.line, message: format!("scenario \"{}\": no When — nothing to run", c.name) });
        } else if c.criteria.is_empty() {
            out.issues.push(Issue {
                line: c.line,
                message: format!("scenario \"{}\": no Then — a scenario without a criterion cannot pass or fail", c.name),
            });
        } else {
            out.scenarios.push(Scenario {
                name: c.name,
                targets: c.targets,
                origin,
                steps: c.steps,
                step_lines: c.step_lines,
                regions: c.regions,
                criteria: c.criteria,
                mask: c.mask,
                model: c.model,
                line: c.line,
            });
        }
    };
    let lines: Vec<&str> = source.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    for (i, raw) in lines.iter().enumerate() {
        let n = i + 1;
        let whole = raw.trim();
        if whole.is_empty() {
            continue;
        }
        let line = if whole.starts_with('#') { whole } else { strip_trailing_comment(whole) };
        if line.is_empty() {
            continue;
        }
        let header = cur.is_some() && !body_started;
        if line.starts_with('#') {
            let list = |s: &str| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
            if let Some(t) = re!(r"(?i)^#\s*targets:\s*(.+)$").captures(line) {
                let l = list(&t[1]);
                match (header, cur.as_mut()) {
                    (true, Some(c)) => c.targets.extend(l),
                    _ => pending_targets.extend(l),
                }
            }
            if let Some(m) = re!(r"(?i)^#\s*mask:\s*(.+)$").captures(line) {
                let l = list(&m[1]);
                match (header, cur.as_mut()) {
                    (true, Some(c)) => c.mask.extend(l),
                    _ => pending_mask.extend(l),
                }
            }
            if let Some(mm) = re!(r"(?i)^#\s*model:\s*([A-Za-z0-9][A-Za-z0-9-]*)").captures(line) {
                if let Some(e) = model_refusal(line, &mm[1]) {
                    out.issues.push(Issue { line: n, message: e });
                }
                match (header, cur.as_mut()) {
                    (true, Some(c)) => c.model = Some(mm[1].to_string()),
                    _ => pending_model = Some(mm[1].to_string()),
                }
            }
            continue;
        }
        if re!(r"(?i)^Feature:").is_match(line) {
            flush(&mut cur, &mut out);
            continue;
        }
        if let Some(sc) = re!(r"(?i)^Scenario:\s*(.+)$").captures(line) {
            flush(&mut cur, &mut out);
            cur = Some(Current {
                name: sc[1].trim().to_string(),
                targets: std::mem::take(&mut pending_targets),
                mask: std::mem::take(&mut pending_mask),
                model: pending_model.take(),
                line: n,
                ..Current::default()
            });
            body_started = false;
            continue;
        }
        let Some(c) = cur.as_mut() else {
            out.issues.push(Issue { line: n, message: format!("\"{line}\" is outside any Scenario") });
            continue;
        };
        body_started = true;
        let issue = |out: &mut ParseResult, message: String| out.issues.push(Issue { line: n, message });
        if let Some(r) = re!(
            r#"(?i)^(?:Given|And)\s+the\s+region\s+"([^"]+)"\s+covers\s+([0-9]+)\s*,\s*([0-9]+)\s+to\s+([0-9]+)\s*,\s*([0-9]+)\s*$"#
        )
        .captures(line)
        {
            let v = |k: usize| number(&r[k]);
            let (c1, r1, c2, r2) = (v(2), v(3), v(4), v(5));
            let (col, row) = (c1.min(c2), r1.min(r2));
            let (cols, rows) = (c1.abs_diff(c2) + 1, r1.abs_diff(r2) + 1);
            if col > 39 || row > 24 || col + cols > 40 || row + rows > 25 {
                issue(&mut out, format!("\"{line}\": the text screen is 40x25, so 0,0 to 39,24 is the whole of it"));
                continue;
            }
            let rect = Rect { col: col as u32, row: row as u32, cols: cols as u32, rows: rows as u32 };
            c.regions.push(RegionDef { name: r[1].to_string(), rect, text: line.to_string() });
            continue;
        }
        if re!(r#"(?i)^(?:Given|And)\s+the\s+region\s+"([^"]+)"\s*$"#).is_match(line) {
            issue(&mut out, c64re_only(line, "a region from the project store (a name without `covers c,r to c,r`)"));
            continue;
        }
        if re!(r"(?i)^(?:Given|And)\s+the\s+region\b").is_match(line) {
            issue(
                &mut out,
                format!(
                    "\"{line}\": a region is either a rectangle — `Given the region \"score\" covers 30,1 to 37,1` — \
                     or a bare name the project store knows"
                ),
            );
            continue;
        }
        if re!(r"(?i)^(?:Given|And)\s+variant\b").is_match(line) {
            issue(&mut out, c64re_only(line, "a variant (a fix assembled or loaded into the machine)"));
            continue;
        }
        if re!(r"(?i)^(?:Then|And)\s+the\s+baseline\b").is_match(line) {
            issue(&mut out, c64re_only(line, "the baseline (a test of a build against its variants)"));
            continue;
        }
        if re!(r"(?i)^Given\s+the\s+mark\b").is_match(line) {
            issue(&mut out, c64re_only(line, "a mark (a snapshot of the machine)"));
            continue;
        }
        if let Some(m) =
            re!(r#"(?i)^Given\s+the\s+(disk|cart|cartridge|image|medium|snapshot)\s+["']([^"']+)["']"#).captures(line)
        {
            if m[1].eq_ignore_ascii_case("snapshot") {
                issue(&mut out, c64re_only(line, "a snapshot"));
                continue;
            }
            c.origin = Some(Origin::Medium { path: m[2].to_string() });
            continue;
        }
        if re!(r"(?i)^Given\s+a\s+bare\s+machine\b").is_match(line) {
            c.origin = Some(Origin::Bare);
            continue;
        }
        if re!(r#"(?i)^When\s+branch\s+["']?[A-Za-z0-9_.-]+["']?\s+runs?\s+for\s+[0-9]+\s*frames?"#).is_match(line) {
            issue(&mut out, c64re_only(line, "a branch run (a branch of the project, from a mark)"));
            continue;
        }
        if let Some(s) = re!(r"(?i)^(?:When|And)\s+(.+)$").captures(line) {
            match parse_step(&s[1]) {
                Some(Err(e)) => {
                    issue(&mut out, e);
                    continue;
                }
                Some(Ok(step)) => {
                    c.steps.push(step);
                    c.step_lines.push(n);
                    continue;
                }
                None => {}
            }
        }
        if let Some(th) = re!(r"(?i)^(?:Then|And)\s+(.+)$").captures(line) {
            let text = th[1].trim().to_string();
            if re!(r#"(?i)^"[^"]+"\s+equals the accepted baseline\s*$"#).is_match(&text) {
                issue(&mut out, c64re_only(line, "the accepted baseline (the project's store of accepted regions)"));
                continue;
            }
            match parse_check(&text) {
                Some(Err(e)) => issue(&mut out, e),
                parsed => c.criteria.push(Criterion {
                    text,
                    check: parsed.and_then(Result::ok),
                    line: n,
                    after_steps: c.steps.len(),
                }),
            }
            continue;
        }
        if re!(r"(?i)^When\b").is_match(line) {
            issue(
                &mut out,
                format!(
                    "\"{line}\" is not a branch run and not a driven step — see the step vocabulary (wait / type / \
                     hold … for N frames / start holding … and release … / wait until / capture / insert / the machine \
                     switches to)"
                ),
            );
            continue;
        }
        issue(&mut out, format!("\"{line}\" is not a Given/When/Then — this notation understands exactly those"));
    }
    flush(&mut cur, &mut out);
    out
}

// ── JSON, in C64RE's shapes (the result's `checks`, and T1's comparison with C64RE's parser) ─────────────────────

pub fn check_json(c: &Check) -> Value {
    match c {
        Check::Memory { address, lens, op, values, window } => {
            let mut v = json!({ "kind": "memory", "address": address, "lens": lens.name(), "op": op.name(), "values": values });
            if let Some(w) = window {
                let mut wj = json!({ "frames": w.frames });
                if let Some(l) = w.line {
                    wj["line"] = json!(l);
                }
                v["window"] = wj;
            }
            v
        }
        Check::Pc { address } => json!({ "kind": "pc", "address": address }),
        Check::ScreenShows { needle } => json!({ "kind": "screenShows", "needle": needle }),
        Check::MenuShows { needle } => json!({ "kind": "menuShows", "needle": needle }),
        Check::ConsoleShows { needle } => json!({ "kind": "consoleShows", "needle": needle }),
    }
}

#[cfg(test)]
pub fn predicate_json(p: &Predicate) -> Value {
    match p {
        Predicate::DriveIdle => json!({ "kind": "driveIdle" }),
        Predicate::ScreenStill { frames } => json!({ "kind": "screenStill", "frames": frames }),
        Predicate::Pc { address } => json!({ "kind": "pc", "address": address }),
        Predicate::ScreenShows { needle } => json!({ "kind": "screenShows", "needle": needle }),
        Predicate::RegionShows { region, needle } => json!({ "kind": "regionShows", "region": region, "needle": needle }),
        Predicate::RegionChanges { region } => json!({ "kind": "regionChanges", "region": region }),
        Predicate::MemoryIs { address, value } => json!({ "kind": "memoryIs", "address": address, "value": value }),
        Predicate::MenuShows { needle } => json!({ "kind": "menuShows", "needle": needle }),
        Predicate::ConsoleShows { needle } => json!({ "kind": "consoleShows", "needle": needle }),
    }
}

pub fn series_read_json(r: &SeriesRead) -> Value {
    json!({ "addr": r.addr, "len": r.len, "lens": r.lens.name(), "label": r.label })
}

#[cfg(test)]
pub fn step_json(s: &Step) -> Value {
    let mut v = match &s.kind {
        StepKind::Wait { count, unit } => {
            json!({ "kind": "wait", "count": count, "unit": if *unit == Unit::Cycles { "cycles" } else { "frames" } })
        }
        StepKind::Type { keys } => json!({ "kind": "type", "keys": keys }),
        StepKind::Key { keys, frames } => json!({ "kind": "key", "keys": keys, "frames": frames }),
        StepKind::KeyDown { keys } => json!({ "kind": "keyDown", "keys": keys }),
        StepKind::KeyUp { keys } => json!({ "kind": "keyUp", "keys": keys }),
        StepKind::JoystickDown { port, directions } => {
            json!({ "kind": "joystickDown", "port": port, "directions": directions })
        }
        StepKind::JoystickUp { port } => json!({ "kind": "joystickUp", "port": port }),
        StepKind::Joystick { port, directions, frames } => {
            json!({ "kind": "joystick", "port": port, "directions": directions, "frames": frames })
        }
        StepKind::WaitUntil { predicate, timeout_frames } => {
            json!({ "kind": "waitUntil", "predicate": predicate_json(predicate), "timeoutFrames": timeout_frames })
        }
        StepKind::Capture { label } => json!({ "kind": "capture", "label": label }),
        StepKind::Insert { path } => json!({ "kind": "insert", "path": path }),
        StepKind::Model { model } => json!({ "kind": "model", "model": model }),
        StepKind::Series { reads, every_frames, frames, line } => {
            let mut v = json!({
                "kind": "series",
                "reads": reads.iter().map(series_read_json).collect::<Vec<_>>(),
                "everyFrames": every_frames,
                "frames": frames,
            });
            if let Some(l) = line {
                v["line"] = json!(l);
            }
            v
        }
        StepKind::MenuButton => json!({ "kind": "menuButton" }),
        StepKind::Rocker { gesture } => json!({ "kind": "rocker", "gesture": gesture }),
    };
    v["text"] = json!(s.text);
    v
}

#[cfg(test)]
/// A scenario in the fields C64RE's parser gives that this port keeps (T1 compares them).
pub fn scenario_json(s: &Scenario) -> Value {
    let origin = match &s.origin {
        Origin::Medium { path } => json!({ "kind": "medium", "path": path }),
        Origin::Bare => json!({ "kind": "bare" }),
    };
    let mut v = json!({
        "name": s.name,
        "targets": s.targets,
        "origin": origin,
        "steps": s.steps.iter().map(step_json).collect::<Vec<_>>(),
        "regions": s.regions.iter().map(|r| json!({
            "name": r.name,
            "rect": { "col": r.rect.col, "row": r.rect.row, "cols": r.rect.cols, "rows": r.rect.rows },
            "text": r.text,
        })).collect::<Vec<_>>(),
        "criteria": s.criteria.iter().map(|c| {
            let mut v = json!({ "text": c.text, "line": c.line, "afterSteps": c.after_steps });
            if let Some(check) = &c.check {
                v["check"] = check_json(check);
            }
            v
        }).collect::<Vec<_>>(),
        "mask": s.mask,
        "line": s.line,
    });
    if let Some(m) = &s.model {
        v["model"] = json!(m);
    }
    v
}
