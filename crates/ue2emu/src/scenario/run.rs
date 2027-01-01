//! One scenario against a machine: C64RE's `runSandbox` (src/reel/run-sandbox.ts, e6849552) — what each step does,
//! when each check is decided, how a wait polls — over [`Target`], with the regions of `runScenario` and the Ultimate's
//! steps (S50 D3). Every advance runs to an absolute C64 cycle (`due`), so the few cycles a stop overshoots by never
//! add up; an input with a cycle of its own is applied where the machine stands at or past that cycle.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};

use super::gherkin::{Check, Lens, Op, Predicate, Scenario, SeriesRead, StepKind, Unit, Window};
use super::offset::{input_offset_for, Placement};
use super::screen::{self, SCREEN_COLS, SCREEN_ROWS};

/// What one typed key costs: held 80 000 cycles, then 80 000 before the next (TRX64 `type_text` as C64RE calls it).
pub const KEY_HOLD: u64 = 80_000;
pub const KEY_CYCLES: u64 = 2 * KEY_HOLD;

/// An input, applied where the machine stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// A C64RE key name (`gherkin::C64_KEY_NAMES`), RESTORE included.
    Key { name: String, down: bool },
    /// The whole state of a control port: exactly these directions held (none: released).
    Joystick { port: u8, directions: Vec<String> },
    /// The menu button (with `--trx-io` a press is the rocker's up and a release nothing).
    MenuButton(bool),
    /// A rocker gesture (`gherkin::ROCKER_GESTURES`).
    Rocker(String),
}

/// The machine's frame, from the C64 it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub model: String,
    pub cycles_per_line: u64,
    pub lines_per_frame: u64,
    /// The raster line a displayed frame starts at (NTSC: past the wrapped window).
    pub first_line: u64,
    /// The line after the visible window, where a window or series samples by default.
    pub probe_line: u64,
    pub cpu_hz: u64,
}

impl Geometry {
    pub fn cycles_per_frame(&self) -> u64 {
        self.cycles_per_line * self.lines_per_frame
    }
}

/// What the VIC shows: the character matrix's address, or a bitmap mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vic {
    pub screen_base: u16,
    pub bitmap: bool,
}

/// The machine a scenario drives. Every call but `run_*`, `insert`, `eject` and `switch_model` leaves it standing.
pub trait Target {
    /// The C64's cycle counter.
    fn clk(&mut self) -> Result<u64>;
    fn geometry(&mut self) -> Result<Geometry>;
    /// The cycle within the displayed frame (TRX64 `vic_line_trace::frame_position`).
    fn frame_position(&mut self) -> Result<u64>;
    /// Run until the C64 has reached cycle `until`; returns the cycle it stands at.
    fn run_to(&mut self, until: u64) -> Result<u64>;
    /// Run until the 6510 fetches an instruction at `pc`, at most to cycle `until`: (cycle, reached).
    fn run_to_pc(&mut self, pc: u16, until: u64) -> Result<(u64, bool)>;
    fn pc(&mut self) -> Result<u16>;
    fn read(&mut self, addr: u16, len: usize, lens: Lens) -> Result<Vec<u8>>;
    fn vic(&mut self) -> Result<Vic>;
    /// A hash of the last complete frame's colour indices.
    fn frame_hash(&mut self) -> Result<u64>;
    /// Drive 8's activity LED; None when the machine has no such light.
    fn drive_busy(&mut self) -> Result<Option<bool>>;
    fn input(&mut self, input: &Input) -> Result<()>;
    /// How long `I press the menu button` holds it, in ms.
    fn button_ms(&mut self) -> Result<u64>;
    /// How long a rocker gesture lasts, in ms.
    fn rocker_ms(&mut self) -> Result<u64>;
    /// The overlay's text, one line per row, while it is on the picture; empty while it is not.
    fn menu_text(&mut self) -> Result<String>;
    /// The firmware console since power-on.
    fn console_text(&mut self) -> Result<String>;
    /// The picture as it is now, as a PNG at `path`.
    fn capture(&mut self, path: &Path) -> Result<()>;
    /// Take the disk out of drive 8, when the medium that comes is a disk; a log line.
    fn eject(&mut self, next: &Path) -> Result<Option<String>>;
    /// A medium in, as `Given the medium` does; a log line.
    fn insert(&mut self, path: &Path) -> Result<String>;
    /// The firmware's System Mode; a log line.
    fn switch_model(&mut self, model: &str) -> Result<String>;
}

pub struct RunOptions<'a> {
    pub placement: Placement,
    /// `<captures>/<scenario>/`.
    pub captures: PathBuf,
    pub resolve_medium: &'a dyn Fn(&str) -> PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FailedAt {
    pub frame: u64,
    pub cycle: u64,
    pub line: u64,
    pub raster_cycle: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub check: Check,
    pub after_steps: usize,
    pub text: String,
    pub line: usize,
    pub pass: bool,
    pub actual: String,
    pub cycle: u64,
    pub failed_at: Option<FailedAt>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRecord {
    pub step: usize,
    pub text: String,
    pub offset: u64,
    pub press_at: u64,
    pub release_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub frame: u64,
    pub c64_cycles: u64,
    pub line: u64,
    pub cycle: u64,
    pub bytes: Vec<u8>,
    pub seen_frame: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeriesResult {
    pub step: usize,
    pub text: String,
    pub reads: Vec<SeriesRead>,
    pub every_frames: u64,
    pub frames: u64,
    pub line: u64,
    pub start_cycle: u64,
    pub end_cycle: u64,
    pub rows: Vec<Row>,
    pub samples: u64,
    pub changes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    pub checks: Vec<CheckResult>,
    pub inputs: Vec<InputRecord>,
    pub series: Vec<SeriesResult>,
    pub captures: Vec<PathBuf>,
    pub log: Vec<String>,
    pub model: String,
    pub end_cycle: u64,
    /// The frame length at the end, in cycles.
    pub frame: u64,
}

/// A region resolved against the VIC's bases at the start: per row, its screen bytes then its colour bytes.
struct Region {
    cols: usize,
    ranges: Vec<(u16, usize, Lens)>,
}

fn hex2(v: u8) -> String {
    format!("${v:02X}")
}

fn hex4(v: u64) -> String {
    format!("${v:04X}")
}

/// `describe(p)` of run-sandbox.ts.
pub fn describe(p: &Predicate) -> String {
    match p {
        Predicate::DriveIdle => "the drive is idle".into(),
        Predicate::ScreenStill { frames } => format!("the screen is still for {frames} frames"),
        Predicate::Pc { address } => format!("the CPU reaches {}", hex4(u64::from(*address))),
        Predicate::ScreenShows { needle } => format!("the screen shows \"{needle}\""),
        Predicate::RegionShows { region, needle } => format!("\"{region}\" shows \"{needle}\""),
        Predicate::RegionChanges { region } => format!("\"{region}\" changes"),
        Predicate::MemoryIs { address, value } => format!("{} is {}", hex4(u64::from(*address)), hex2(*value)),
        Predicate::MenuShows { needle } => format!("the menu shows \"{needle}\""),
        Predicate::ConsoleShows { needle } => format!("the console shows \"{needle}\""),
    }
}

/// The overlay's text, per line as the screen is matched.
fn menu_shows(text: &str, needle: &str) -> bool {
    let want = screen::normalize(needle);
    !want.is_empty() && text.lines().any(|l| screen::normalize(l).contains(&want))
}

fn first_lines(text: &str, n: usize) -> String {
    text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).take(n).map(str::trim).collect::<Vec<_>>().join(" / ")
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join(" / ")
}

/// The ms of a press as C64 cycles.
fn ms_cycles(ms: u64, g: &Geometry) -> u64 {
    (ms * g.cpu_hz).div_ceil(1000)
}

/// The key events of `type_text(now, text, KEY_HOLD, KEY_HOLD)` (TRX64 keyboard.rs `lookup_char`): a key per
/// character from `now` on, SHIFT with it for the shifted ones, an unknown character skipped without a slot.
pub fn type_events(now: u64, text: &str) -> Vec<(u64, Input)> {
    let shifted = |c: char| match c {
        '"' => Some("2"),
        '(' => Some("8"),
        ')' => Some("9"),
        '?' => Some("/"),
        '<' => Some(","),
        '>' => Some("."),
        '[' => Some(":"),
        ']' => Some(";"),
        '!' => Some("1"),
        '#' => Some("3"),
        '$' => Some("4"),
        '%' => Some("5"),
        '&' => Some("6"),
        '\'' => Some("7"),
        _ => None,
    };
    let single = |k: &str| k.chars().count() == 1 && super::gherkin::C64_KEY_NAMES.contains(&k);
    let mut out = Vec::new();
    let mut off = 0;
    for ch in text.chars() {
        let key = match ch {
            ' ' => Some(("SPACE".to_string(), false)),
            '\n' | '\r' => Some(("RETURN".to_string(), false)),
            '\t' => None,
            _ => {
                let up = ch.to_ascii_uppercase().to_string();
                if single(&up) {
                    Some((up, false))
                } else {
                    shifted(ch).or_else(|| shifted(ch.to_ascii_uppercase())).filter(|b| single(b)).map(|b| (b.to_string(), true))
                }
            }
        };
        let Some((key, shift)) = key else { continue };
        let (start, end) = (now + off, now + off + KEY_HOLD);
        out.push((start, Input::Key { name: key.clone(), down: true }));
        if shift {
            out.push((start, Input::Key { name: "L_SHIFT".into(), down: true }));
        }
        out.push((end, Input::Key { name: key, down: false }));
        if shift {
            out.push((end, Input::Key { name: "L_SHIFT".into(), down: false }));
        }
        off += KEY_CYCLES;
    }
    out
}

/// The schedule: `due` is where the run should be, `at` where the machine stands; inputs with a cycle wait in
/// `queue` until the machine stands at or past it.
struct Run<'t> {
    t: &'t mut dyn Target,
    g: Geometry,
    f: u64,
    due: u64,
    at: u64,
    queue: Vec<(u64, u64, Input)>,
    seq: u64,
}

impl Run<'_> {
    fn read_machine(&mut self) -> Result<()> {
        self.g = self.t.geometry()?;
        self.f = self.g.cycles_per_frame();
        self.at = self.t.clk()?;
        Ok(())
    }

    fn resync(&mut self) {
        self.due = self.at;
    }

    fn schedule(&mut self, cycle: u64, input: Input) {
        self.seq += 1;
        let pos = self.queue.partition_point(|(c, s, _)| (*c, *s) <= (cycle, self.seq));
        self.queue.insert(pos, (cycle, self.seq, input));
    }

    /// An input now, or at `at` when it has a cycle.
    fn press(&mut self, at: Option<u64>, input: Input) -> Result<()> {
        match at {
            Some(c) => {
                self.schedule(c, input);
                self.apply_due()
            }
            None => self.t.input(&input),
        }
    }

    fn apply_due(&mut self) -> Result<()> {
        while self.queue.first().is_some_and(|(c, _, _)| *c <= self.at) {
            let (_, _, input) = self.queue.remove(0);
            self.t.input(&input)?;
        }
        Ok(())
    }

    fn run_cycles(&mut self, total: u64) -> Result<()> {
        self.due += total;
        self.run_due()
    }

    fn run_due(&mut self) -> Result<()> {
        loop {
            self.apply_due()?;
            if self.at >= self.due {
                return Ok(());
            }
            let target = self.queue.first().map_or(self.due, |(c, _, _)| (*c).min(self.due));
            let stop = self.t.run_to(target)?;
            self.at = if stop > self.at { stop } else { target };
        }
    }

    fn probe_line(&self, asked: Option<u64>) -> Result<u64> {
        match asked {
            Some(l) if l >= self.g.lines_per_frame => bail!(
                "raster line {l} does not exist on {}, which has {} lines (0 to {})",
                self.g.model,
                self.g.lines_per_frame,
                self.g.lines_per_frame - 1
            ),
            Some(l) => Ok(l),
            None => Ok(self.g.probe_line),
        }
    }

    /// TRX64's frame probe: a sample per frame at cycle 0 of `line`, `frames` of them. With `expect` it stops at the
    /// first sample that differs; else it keeps the first row and the rows that changed.
    fn probe(&mut self, line: u64, frames: u64, reads: &[(u16, usize, Lens)], expect: Option<&[u8]>) -> Result<Probe> {
        let (cpl, lpf) = (self.g.cycles_per_line, self.g.lines_per_frame);
        let cpf = cpl * lpf;
        let target = ((line + lpf - self.g.first_line) % lpf) * cpl;
        let mut rows: Vec<Row> = Vec::new();
        for frame in 0..frames {
            let pos = self.t.frame_position()? % cpf;
            let delta = if frame == 0 { (target + cpf - pos) % cpf } else { (target + cpf - pos - 1) % cpf + 1 };
            self.due = self.at + delta;
            self.run_due()?;
            let mut bytes = Vec::new();
            for &(addr, len, lens) in reads {
                bytes.extend(self.t.read(addr, len, lens)?);
            }
            let pos = self.t.frame_position()? % cpf;
            let row = Row { frame, c64_cycles: self.at, line: (pos / cpl + self.g.first_line) % lpf, cycle: pos % cpl, bytes, seen_frame: None };
            if let Some(want) = expect {
                if row.bytes != want {
                    return Ok(Probe::Failed(row));
                }
                continue;
            }
            if rows.last().is_none_or(|last| last.bytes != row.bytes) {
                rows.push(row);
            }
        }
        Ok(Probe::Done(rows))
    }
}

enum Probe {
    Done(Vec<Row>),
    Failed(Row),
}

/// `everyNth`: the rows of a change series read every `every` frames.
fn every_nth(rows: &[Row], every: u64, frames: u64) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut j = 0;
    let mut last: Option<&Vec<u8>> = None;
    let mut f = 0;
    while f < frames {
        while j + 1 < rows.len() && rows[j + 1].frame <= f {
            j += 1;
        }
        let Some(row) = rows.get(j) else { break };
        if last != Some(&row.bytes) {
            out.push(Row { frame: f, seen_frame: Some(row.frame), ..row.clone() });
            last = Some(&row.bytes);
        }
        f += every;
    }
    out
}

/// Run `sc` on `t`, which stands where the scenario starts (booted, its medium in).
pub fn run(t: &mut dyn Target, sc: &Scenario, opts: &RunOptions) -> Result<RunResult> {
    let g = t.geometry()?;
    let mut r = Run { t, f: g.cycles_per_frame(), g, due: 0, at: 0, queue: Vec::new(), seq: 0 };
    r.read_machine()?;
    r.resync();
    let mut out = RunResult { model: r.g.model.clone(), ..RunResult::default() };

    // Regions resolve once, against the VIC's bases at the start (run-scenario.ts).
    let mut regions: Vec<(String, Region)> = Vec::new();
    if !sc.regions.is_empty() {
        let base = r.t.vic()?.screen_base;
        for def in &sc.regions {
            let mut ranges = Vec::new();
            for row in 0..def.rect.rows {
                let off = ((def.rect.row + row) as usize * SCREEN_COLS + def.rect.col as usize) as u16;
                ranges.push((base.wrapping_add(off), def.rect.cols as usize, Lens::Ram));
                ranges.push((0xD800u16.wrapping_add(off), def.rect.cols as usize, Lens::Io));
            }
            regions.retain(|(n, _)| *n != def.name);
            regions.push((def.name.clone(), Region { cols: def.rect.cols as usize, ranges }));
        }
    }

    let checks: Vec<_> = sc.criteria.iter().filter_map(|c| c.check.clone().map(|k| (k, c))).collect();
    decide_after(&mut r, &checks, 0, &mut out)?;
    for (i, step) in sc.steps.iter().enumerate() {
        let f = r.f;
        let offset = |r: &Run| input_offset_for(opts.placement, i, r.f);
        // C64RE `pressAt`: the cycle the step presses at, recorded.
        let press_at = |r: &mut Run, out: &mut RunResult, hold: Option<u64>| -> Option<u64> {
            let off = input_offset_for(opts.placement, i, r.f)?;
            let press = r.at + off;
            out.inputs.push(InputRecord { step: i, text: step.text.clone(), offset: off, press_at: press, release_at: hold.map(|h| press + h) });
            Some(press)
        };
        match &step.kind {
            StepKind::Wait { count, unit } => r.run_cycles(if *unit == Unit::Cycles { *count } else { count * f })?,
            StepKind::Type { keys } => {
                let off = offset(&r);
                if let Some(off) = off {
                    r.run_cycles(off)?;
                    out.inputs.push(InputRecord { step: i, text: step.text.clone(), offset: off, press_at: r.at, release_at: None });
                }
                for (c, input) in type_events(r.at, keys) {
                    r.schedule(c, input);
                }
                let len = keys.encode_utf16().count() as u64;
                r.run_cycles((f * 4).max(len * KEY_CYCLES + f * 2).saturating_sub(off.unwrap_or(0)))?;
            }
            StepKind::Key { keys, frames } => {
                let press = press_at(&mut r, &mut out, Some(frames * f));
                for k in keys {
                    r.press(press, Input::Key { name: k.clone(), down: true })?;
                }
                if let Some(p) = press {
                    for k in keys {
                        r.schedule(p + frames * f, Input::Key { name: k.clone(), down: false });
                    }
                }
                r.run_cycles(frames * f)?;
                if press.is_none() {
                    for k in keys {
                        r.t.input(&Input::Key { name: k.clone(), down: false })?;
                    }
                }
            }
            StepKind::KeyDown { keys } | StepKind::KeyUp { keys } => {
                let down = matches!(step.kind, StepKind::KeyDown { .. });
                let press = press_at(&mut r, &mut out, None);
                for k in keys {
                    r.press(press, Input::Key { name: k.clone(), down })?;
                }
            }
            StepKind::JoystickDown { port, directions } => {
                let press = press_at(&mut r, &mut out, None);
                r.press(press, Input::Joystick { port: *port, directions: directions.clone() })?;
            }
            StepKind::JoystickUp { port } => {
                let press = press_at(&mut r, &mut out, None);
                r.press(press, Input::Joystick { port: *port, directions: Vec::new() })?;
            }
            StepKind::Joystick { port, directions, frames } => {
                let press = press_at(&mut r, &mut out, Some(frames * f));
                r.press(press, Input::Joystick { port: *port, directions: directions.clone() })?;
                if let Some(p) = press {
                    r.schedule(p + frames * f, Input::Joystick { port: *port, directions: Vec::new() });
                }
                r.run_cycles(frames * f)?;
                if press.is_none() {
                    r.t.input(&Input::Joystick { port: *port, directions: Vec::new() })?;
                }
            }
            StepKind::MenuButton | StepKind::Rocker { .. } => {
                let (ms, down, up) = match &step.kind {
                    StepKind::Rocker { gesture } => (r.t.rocker_ms()?, Input::Rocker(gesture.clone()), None),
                    _ => (r.t.button_ms()?, Input::MenuButton(true), Some(Input::MenuButton(false))),
                };
                let hold = ms_cycles(ms, &r.g);
                let press = press_at(&mut r, &mut out, Some(hold));
                r.press(press, down)?;
                if let (Some(p), Some(up)) = (press, up.clone()) {
                    r.schedule(p + hold, up);
                }
                r.run_cycles(hold)?;
                if let (None, Some(up)) = (press, up) {
                    r.t.input(&up)?;
                }
            }
            StepKind::Series { reads, every_frames, frames, line } => {
                let line = r.probe_line(*line)?;
                let start_cycle = r.at;
                let ranges: Vec<_> = reads.iter().map(|rd| (rd.addr, rd.len, rd.lens)).collect();
                let Probe::Done(rows) = r.probe(line, *frames, &ranges, None)? else { unreachable!("a series does not assert") };
                r.resync();
                let (rows, samples, changes) = if *every_frames > 1 {
                    let nth = every_nth(&rows, *every_frames, *frames);
                    let n = nth.len() as u64;
                    (nth, frames.div_ceil(*every_frames), n.saturating_sub(1))
                } else {
                    let n = rows.len() as u64;
                    (rows, *frames, n.saturating_sub(1))
                };
                out.log.push(format!("{i}: {} — {samples} samples, {} rows (cycle {start_cycle} to {})", step.text, rows.len(), r.at));
                out.series.push(SeriesResult {
                    step: i,
                    text: step.text.clone(),
                    reads: reads.clone(),
                    every_frames: *every_frames,
                    frames: *frames,
                    line,
                    start_cycle,
                    end_cycle: r.at,
                    rows,
                    samples,
                    changes,
                });
            }
            StepKind::WaitUntil { predicate, timeout_frames } => {
                let frames = wait_until(&mut r, predicate, *timeout_frames, &regions)?;
                let at = r.t.clk()?;
                out.log.push(format!("{i}: {} — after {frames} frames (cycle {at})", step.text));
            }
            StepKind::Insert { path } => {
                let path = (opts.resolve_medium)(path);
                if let Some(line) = r.t.eject(&path)? {
                    out.log.push(line);
                }
                r.read_machine()?;
                r.resync();
                r.run_cycles(f * 30)?;
                let line = r.t.insert(&path)?;
                out.log.push(line);
                r.read_machine()?;
                r.resync();
                r.run_cycles(r.f * 30)?;
                out.log.push(format!("{i}: {} -> {}", step.text, path.display()));
            }
            StepKind::Model { model } => {
                let from = r.g.model.clone();
                let line = r.t.switch_model(model)?;
                r.read_machine()?;
                r.resync();
                out.model = r.g.model.clone();
                out.log.push(format!("{i}: {} — {from} → {} ({line})", step.text, r.g.model));
            }
            StepKind::Capture { label } => {
                let path = opts.captures.join(format!("{label}.png"));
                r.t.capture(&path)?;
                out.log.push(format!("{i}: {} -> {} (cycle {})", step.text, path.display(), r.at));
                out.captures.push(path);
            }
        }
        decide_after(&mut r, &checks, i + 1, &mut out)?;
    }
    out.end_cycle = r.t.clk()?;
    out.frame = r.f;
    Ok(out)
}

/// `decideChecksAfter(n)`: every check written after exactly `n` steps, where the run is now.
fn decide_after(r: &mut Run, checks: &[(Check, &super::gherkin::Criterion)], n: usize, out: &mut RunResult) -> Result<()> {
    for (check, c) in checks.iter().filter(|(_, c)| c.after_steps == n) {
        let base = |pass, actual, cycle, failed_at| CheckResult {
            check: check.clone(),
            after_steps: n,
            text: c.text.clone(),
            line: c.line,
            pass,
            actual,
            cycle,
            failed_at,
        };
        if let Check::Memory { address, lens, op, values, window: Some(w) } = check {
            let (pass, actual, cycle, failed_at) = decide_window(r, *address, *lens, *op, values, *w)?;
            out.checks.push(base(pass, actual, cycle, failed_at));
            continue;
        }
        let (pass, actual) = decide(r, check)?;
        let cycle = r.t.clk()?;
        out.checks.push(base(pass, actual, cycle, None));
    }
    Ok(())
}

/// The character matrix as the VIC addresses it, or why there is none.
fn screen_codes(r: &mut Run) -> Result<Result<Vec<u8>, String>> {
    let vic = r.t.vic()?;
    if vic.bitmap {
        return Ok(Err("the VIC is in a bitmap mode, so there is no character matrix to read — ask for a frame instead".into()));
    }
    if vic.screen_base == 0 {
        return Ok(Err("the VIC's registers are still zero, so the machine has not finished booting — there is no screen \
                       matrix yet, only the zero page at $0000"
            .into()));
    }
    Ok(Ok(r.t.read(vic.screen_base, SCREEN_COLS * SCREEN_ROWS, Lens::Ram)?))
}

fn decide(r: &mut Run, check: &Check) -> Result<(bool, String)> {
    Ok(match check {
        Check::Pc { address } => {
            let pc = r.t.pc()?;
            (pc == *address, format!("PC {}", hex4(u64::from(pc))))
        }
        Check::ScreenShows { needle } => match screen_codes(r)? {
            Err(why) => (false, format!("the screen cannot be read as text — {why}")),
            Ok(codes) => {
                let shown = screen::shown(&codes, SCREEN_COLS, 6);
                (screen::shows(&codes, needle, SCREEN_COLS), if shown.is_empty() { "a blank screen".into() } else { shown })
            }
        },
        Check::MenuShows { needle } => {
            let text = r.t.menu_text()?;
            let shown = first_lines(&text, 6);
            (menu_shows(&text, needle), if shown.is_empty() { "the menu is not on the screen".into() } else { shown })
        }
        Check::ConsoleShows { needle } => {
            let text = r.t.console_text()?;
            let shown = last_lines(&text, 3);
            (text.contains(needle.as_str()), if shown.is_empty() { "nothing on the console".into() } else { format!("… {shown}") })
        }
        Check::Memory { address, lens, op, values, .. } => {
            let len = if *op == Op::Is { values.len() } else { 1 };
            let got = r.t.read(*address, len, *lens)?;
            let actual = got.iter().map(|&b| hex2(b)).collect::<Vec<_>>().join(" ");
            let pass = match op {
                Op::Is => got == *values,
                Op::IsNot => got.first() != values.first(),
                Op::OneOf => got.first().is_some_and(|b| values.contains(b)),
            };
            (pass, actual)
        }
    })
}

/// A memory check over a window of frames (Spec 899 D3): `is` stops at the first failing frame; `is not` and
/// `is one of` read the series and fail on its first row that breaks them.
fn decide_window(
    r: &mut Run,
    address: u16,
    lens: Lens,
    op: Op,
    values: &[u8],
    w: Window,
) -> Result<(bool, String, u64, Option<FailedAt>)> {
    let line = r.probe_line(w.line)?;
    let failed = |row: &Row, actual: String| {
        (false, actual, row.c64_cycles, Some(FailedAt { frame: row.frame, cycle: row.c64_cycles, line: row.line, raster_cycle: row.cycle }))
    };
    let held = format!("held for {} frames", w.frames);
    if op == Op::Is {
        let probe = r.probe(line, w.frames, &[(address, values.len(), lens)], Some(values))?;
        r.resync();
        return Ok(match probe {
            Probe::Done(_) => (true, held, r.at, None),
            Probe::Failed(row) => {
                let what = row
                    .bytes
                    .iter()
                    .zip(values)
                    .enumerate()
                    .filter(|(_, (g, w))| g != w)
                    .map(|(k, (g, w))| format!("{} is {}, wanted {}", hex4(u64::from(address) + k as u64), hex2(*g), hex2(*w)))
                    .collect::<Vec<_>>()
                    .join("; ");
                let actual = format!(
                    "frame {}, cycle {} (raster line {}, cycle {}): {what} — it held for {} frames before that",
                    row.frame, row.c64_cycles, row.line, row.cycle, row.frame
                );
                failed(&row, actual)
            }
        });
    }
    let Probe::Done(rows) = r.probe(line, w.frames, &[(address, 1, lens)], None)? else { unreachable!("no expectation") };
    r.resync();
    let holds = |b: u8| if op == Op::IsNot { Some(&b) != values.first() } else { values.contains(&b) };
    if let Some(bad) = rows.iter().find(|row| !holds(row.bytes[0])) {
        let want = if op == Op::IsNot {
            format!("anything but {}", hex2(values[0]))
        } else {
            format!("one of {}", values.iter().map(|&v| hex2(v)).collect::<Vec<_>>().join(", "))
        };
        let actual = format!(
            "frame {}, cycle {} (raster line {}, cycle {}): {} is {}, wanted {want} — it held for {} frames before that",
            bad.frame,
            bad.c64_cycles,
            bad.line,
            bad.cycle,
            hex4(u64::from(address)),
            hex2(bad.bytes[0]),
            bad.frame
        );
        return Ok(failed(bad, actual));
    }
    Ok((true, held, r.at, None))
}

fn region_bytes(r: &mut Run, regions: &[(String, Region)], name: &str) -> Result<(Vec<u8>, usize)> {
    let Some((_, region)) = regions.iter().find(|(n, _)| n == name) else {
        bail!(
            "the scenario uses the region \"{name}\", which it never defines. Add `Given the region \"{name}\" covers \
             c,r to c,r`, or name one the project store knows."
        );
    };
    let mut bytes = Vec::new();
    for &(addr, len, lens) in &region.ranges {
        bytes.extend(r.t.read(addr, len, lens)?);
    }
    Ok((bytes, region.cols))
}

/// Run until the 6510 fetches `address`, within `timeout` frames; the whole frames that passed.
fn wait_for_pc(r: &mut Run, address: u16, timeout: u64) -> Result<u64> {
    if r.t.pc()? == address {
        return Ok(0);
    }
    let from = r.at;
    let budget = timeout * r.f;
    let (stop, hit) = r.t.run_to_pc(address, r.at + budget)?;
    r.at = if stop > r.at { stop } else { r.at + budget };
    r.resync();
    if hit {
        return Ok((r.at - from) / r.f);
    }
    let pc = r.t.pc()?;
    bail!(
        "\"{}\" did not happen within {timeout} frames (PC now {}) — no instruction was fetched from that address in \
         the whole window",
        describe(&Predicate::Pc { address }),
        hex4(u64::from(pc))
    )
}

/// Advance a frame at a time until the predicate holds; the frames it took.
fn wait_until(r: &mut Run, pred: &Predicate, timeout: u64, regions: &[(String, Region)]) -> Result<u64> {
    let (mut stable_for, mut longest, mut last_hash, mut ever_busy) = (0u64, 0u64, None::<u64>, false);
    let mut first_region: Option<Vec<u8>> = None;
    let mut saw_text = false;
    for elapsed in 0..timeout {
        match pred {
            Predicate::Pc { address } => return wait_for_pc(r, *address, timeout),
            Predicate::ScreenShows { needle } => match screen_codes(r)? {
                Err(why) => bail!(
                    "\"{}\": {why}. Anchor on \"the drive is idle\", \"the screen is still\", or a memory value.",
                    describe(pred)
                ),
                Ok(codes) => {
                    saw_text = true;
                    if screen::shows(&codes, needle, SCREEN_COLS) {
                        return Ok(elapsed);
                    }
                }
            },
            Predicate::RegionShows { region, needle } => {
                let (codes, cols) = region_bytes(r, regions, region)?;
                saw_text = true;
                if screen::shows(&codes, needle, cols) {
                    return Ok(elapsed);
                }
            }
            Predicate::RegionChanges { region } => {
                let (now, _) = region_bytes(r, regions, region)?;
                match &first_region {
                    None => first_region = Some(now),
                    Some(first) if *first != now => return Ok(elapsed),
                    Some(_) => {}
                }
            }
            Predicate::MemoryIs { address, value } => {
                if r.t.read(*address, 1, Lens::Cpu)?.first() == Some(value) {
                    return Ok(elapsed);
                }
            }
            Predicate::ScreenStill { frames } => {
                let h = r.t.frame_hash()?;
                if last_hash == Some(h) {
                    stable_for += 1;
                    longest = longest.max(stable_for);
                    if stable_for >= *frames {
                        return Ok(elapsed);
                    }
                } else {
                    stable_for = 0;
                    last_hash = Some(h);
                }
            }
            Predicate::DriveIdle => {
                let Some(busy) = r.t.drive_busy()? else {
                    bail!("the machine reports no drive activity LED, so \"the drive is idle\" cannot be answered — it fails rather than guessing");
                };
                if busy {
                    ever_busy = true;
                } else if ever_busy {
                    return Ok(elapsed);
                }
            }
            Predicate::MenuShows { needle } => {
                if menu_shows(&r.t.menu_text()?, needle) {
                    return Ok(elapsed);
                }
            }
            Predicate::ConsoleShows { needle } => {
                if r.t.console_text()?.contains(needle.as_str()) {
                    return Ok(elapsed);
                }
            }
        }
        r.run_cycles(r.f)?;
    }
    let pc = r.t.pc()?;
    let extra = match pred {
        Predicate::ScreenStill { frames } => format!(
            "; the longest still stretch was {longest} frames, short of the {frames} asked for — a blinking cursor or an \
             animated screen never settles, so use \"the drive is idle\", \"the CPU reaches $XXXX\", or a plain wait there"
        ),
        Predicate::ScreenShows { .. } | Predicate::RegionShows { .. } if saw_text => {
            let (codes, cols) = match pred {
                Predicate::RegionShows { region, .. } => {
                    let (b, _) = region_bytes(r, regions, region)?;
                    let n = b.len();
                    (b, n)
                }
                _ => (screen_codes(r)?.unwrap_or_default(), SCREEN_COLS),
            };
            let shown = screen::shown(&codes, cols, 4);
            if shown.is_empty() { "; the screen was blank throughout".into() } else { format!("; what it showed instead: {shown}") }
        }
        Predicate::DriveIdle if !ever_busy => "; the drive never became busy at all, so there was no load to wait for — \
                                              the command may not have been accepted, or the keys arrived before the \
                                              editor was reading"
            .into(),
        Predicate::MenuShows { .. } => {
            let shown = first_lines(&r.t.menu_text()?, 4);
            if shown.is_empty() { "; the menu was not on the screen".into() } else { format!("; the menu showed: {shown}") }
        }
        _ => String::new(),
    };
    Err(anyhow!("\"{}\" did not happen within {timeout} frames (PC now {}){extra}", describe(pred), hex4(u64::from(pc))))
}
