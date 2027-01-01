//! S50 T1 (the notation against C64RE's own parser), T2 (absolute cycle targets), T3 (checks, verdicts, exit codes)
//! and T6 (input placement), against a fake machine.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use super::gherkin::{parse_feature, scenario_json, Lens, Scenario};
use super::offset::{input_offset_for, mix32, sweep_offsets, sweep_refusal, Placement};
use super::report::{exit_code, verdict_of, ScenarioResult, Verdict};
use super::run::{self, Geometry, Input, RunOptions, RunResult, Target, Vic};

// ── T1 ───────────────────────────────────────────────────────────────────────────────────────────────────────────

/// What C64RE's parser makes of every vocabulary sample and of the refused constructs: `scripts/scenario-golden.mjs`.
const GOLDEN: &str = include_str!("c64re-golden.json");

/// The vocabulary samples S50 D1 leaves to C64RE: ue2emu refuses them with a line that says so.
fn d1_case(name: &str) -> bool {
    name.contains("variant")
        || name.ends_with("Given the region \"<name>\"")
        || name.contains("set the anchor")
        || name.contains("accepted baseline")
}

/// Ours, with the Ultimate's forms named in the unknown-predicate message taken back out (S50 D3).
fn issues_of(src: &str) -> Vec<Value> {
    parse_feature(src)
        .issues
        .iter()
        .map(|i| {
            let m = i.message.split("; and the Ultimate's").next().unwrap_or_default();
            serde_json::json!({ "line": i.line, "message": m })
        })
        .collect()
}

/// C64RE leaves a named region's missing rectangle out; ours always has one.
fn golden_scenarios(case: &Value) -> Vec<Value> {
    case["scenarios"].as_array().cloned().unwrap_or_default()
}

#[test]
fn t1_the_notation_is_c64res() {
    let golden: Value = serde_json::from_str(GOLDEN).expect("golden JSON");
    let cases = golden["cases"].as_array().expect("cases");
    assert!(cases.len() >= 60, "{} cases", cases.len());
    let mut d1 = 0;
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let src = case["src"].as_str().unwrap();
        let ours = parse_feature(src);
        if d1_case(name) {
            d1 += 1;
            assert!(
                ours.issues.iter().any(|i| i.message.contains("is C64RE's — ue2emu does not build it")),
                "{name}: a D1 form must be refused as C64RE's, got {:?}",
                ours.issues
            );
            continue;
        }
        assert_eq!(issues_of(src), case["issues"].as_array().cloned().unwrap_or_default(), "{name}: issues\n{src}");
        let got: Vec<Value> = ours.scenarios.iter().map(scenario_json).collect();
        assert_eq!(got, golden_scenarios(case), "{name}: scenarios\n{src}");
    }
    assert_eq!(d1, 4, "the D1 vocabulary samples");
}

#[test]
fn t1_the_d1_forms_are_refused_where_c64re_takes_them() {
    let forms = [
        ("Scenario: s\n  Given the snapshot \"rec.c64re\"\n  When I wait 1 frames\n  Then it works\n", 2, "`Given the snapshot`"),
        ("Scenario: s\n  Given the mark \"m\"\n  When I wait 1 frames\n  Then it works\n", 2, "`Given the mark`"),
        ("Scenario: s\n  Given a bare machine\n  When I set the anchor \"a\"\n  Then it works\n", 3, "anchor"),
        ("Scenario: s\n  Given a bare machine\n  When I wait 1 frames\n  Then \"score\" equals the accepted baseline\n", 4, "baseline"),
        ("Scenario: s\n  Given a bare machine\n  And the region \"lives\"\n  When I wait 1 frames\n  Then it works\n", 3, "region"),
        ("Scenario: s\n  Given a bare machine\n  And variant \"v\" loads \"x.prg\"\n  When I wait 1 frames\n  Then it works\n", 3, "variant"),
        ("Scenario: s\n  Given a bare machine\n  When I wait 1 frames\n  Then the baseline fails\n", 4, "baseline"),
    ];
    for (src, line, what) in forms {
        let issues = parse_feature(src).issues;
        assert!(
            issues.iter().any(|i| i.line == line && i.message.contains("C64RE's") && i.message.contains("S50")),
            "{what}: {issues:?}"
        );
    }
}

#[test]
fn t1_the_ultimate_forms() {
    let src = "Scenario: menu\n  Given a bare machine\n  When I press the menu button\n  And I use the rocker \"down-long\"\n  \
               And I wait until the menu shows \"C64 Machine\" within 100 frames\n  And I wait until the console shows \
               \"ready\" within 10 frames\n  Then the menu shows \"Disk\"\n  And the console shows \"boot\"\n";
    let p = parse_feature(src);
    assert!(p.issues.is_empty(), "{:?}", p.issues);
    let sc = &p.scenarios[0];
    assert_eq!(sc.steps.len(), 4);
    assert!(sc.steps[0].is_input() && sc.steps[1].is_input());
    assert!(sc.criteria.iter().all(|c| c.check.is_some()), "{:?}", sc.criteria);
    for (bad, want) in [
        ("I use the rocker \"left\"", "rocker's gestures"),
        ("I press the menu", "the Ultimate's buttons"),
        ("the machine switches to c64-pal-60", "c64-pal or c64-ntsc"),
    ] {
        let src = format!("Scenario: s\n  Given a bare machine\n  When {bad}\n  Then it works\n");
        let issues = parse_feature(&src).issues;
        assert!(issues.iter().any(|i| i.message.contains(want)), "{bad}: {issues:?}");
    }
    let header = parse_feature("# model: c64-drean\nScenario: s\n  Given a bare machine\n  When I wait 1 frames\n  Then it works\n");
    assert!(header.issues.iter().any(|i| i.line == 1), "{:?}", header.issues);
}

// ── the fake machine ─────────────────────────────────────────────────────────────────────────────────────────────

/// A C64 that stops a run at the next "instruction boundary" past the target: `step` cycles apart.
struct Fake {
    clk: u64,
    g: Geometry,
    step: u64,
    mem: Vec<u8>,
    /// Bytes that change at a cycle.
    writes: Vec<(u64, u16, u8)>,
    /// The cycle the 6510 fetches an address at.
    fetch: Option<(u64, u16)>,
    pc: u16,
    inputs: Vec<(u64, Input)>,
    busy: Option<(u64, u64)>,
    menu: String,
    console: String,
    captures: Vec<PathBuf>,
    models: Vec<String>,
}

fn pal() -> Geometry {
    Geometry { model: "c64-pal".into(), cycles_per_line: 63, lines_per_frame: 312, first_line: 0, probe_line: 300, cpu_hz: 985_248 }
}

fn ntsc() -> Geometry {
    Geometry { model: "c64-ntsc".into(), cycles_per_line: 65, lines_per_frame: 263, first_line: 0, probe_line: 250, cpu_hz: 1_022_727 }
}

impl Fake {
    fn new(g: Geometry) -> Fake {
        let mut mem = vec![0u8; 0x10000];
        mem[0x0400..0x07E8].fill(0x20);
        // READY. at the top of the screen.
        for (i, c) in [18u8, 5, 1, 4, 25, 46].iter().enumerate() {
            mem[0x0400 + i] = *c;
        }
        Fake {
            clk: 1_000_003,
            g,
            step: 5,
            mem,
            writes: Vec::new(),
            fetch: None,
            pc: 0xE5CD,
            inputs: Vec::new(),
            busy: None,
            menu: String::new(),
            console: String::new(),
            captures: Vec::new(),
            models: Vec::new(),
        }
    }

    fn advance(&mut self, to: u64) {
        let old = self.clk;
        self.clk = to;
        for &(c, a, v) in &self.writes {
            if c > old && c <= to {
                self.mem[a as usize] = v;
            }
        }
    }
}

impl Target for Fake {
    fn clk(&mut self) -> Result<u64> {
        Ok(self.clk)
    }
    fn geometry(&mut self) -> Result<Geometry> {
        Ok(self.g.clone())
    }
    fn frame_position(&mut self) -> Result<u64> {
        Ok(self.clk % self.g.cycles_per_frame())
    }
    fn run_to(&mut self, until: u64) -> Result<u64> {
        if until > self.clk {
            // The first boundary at or past the target.
            let n = (until - self.clk).div_ceil(self.step);
            self.advance(self.clk + n * self.step);
        }
        Ok(self.clk)
    }
    fn run_to_pc(&mut self, pc: u16, until: u64) -> Result<(u64, bool)> {
        match self.fetch {
            Some((c, a)) if a == pc && c > self.clk && c <= until => {
                self.advance(c);
                self.pc = pc;
                Ok((c, true))
            }
            _ => Ok((self.run_to(until)?, false)),
        }
    }
    fn pc(&mut self) -> Result<u16> {
        Ok(self.pc)
    }
    fn read(&mut self, addr: u16, len: usize, _lens: Lens) -> Result<Vec<u8>> {
        Ok((0..len).map(|i| self.mem[addr.wrapping_add(i as u16) as usize]).collect())
    }
    fn vic(&mut self) -> Result<Vic> {
        Ok(Vic { screen_base: 0x0400, bitmap: false })
    }
    fn frame_hash(&mut self) -> Result<u64> {
        Ok(0)
    }
    fn drive_busy(&mut self) -> Result<Option<bool>> {
        Ok(self.busy.map(|(a, b)| self.clk >= a && self.clk < b))
    }
    fn input(&mut self, input: &Input) -> Result<()> {
        self.inputs.push((self.clk, input.clone()));
        Ok(())
    }
    fn button_ms(&mut self) -> Result<u64> {
        Ok(100)
    }
    fn rocker_ms(&mut self) -> Result<u64> {
        Ok(200)
    }
    fn menu_text(&mut self) -> Result<String> {
        Ok(self.menu.clone())
    }
    fn console_text(&mut self) -> Result<String> {
        Ok(self.console.clone())
    }
    fn capture(&mut self, path: &Path) -> Result<()> {
        self.captures.push(path.to_path_buf());
        Ok(())
    }
    fn eject(&mut self, _next: &Path) -> Result<Option<String>> {
        Ok(None)
    }
    fn insert(&mut self, path: &Path) -> Result<String> {
        Ok(format!("in {}", path.display()))
    }
    fn switch_model(&mut self, model: &str) -> Result<String> {
        self.models.push(model.into());
        self.g = if model == "c64-ntsc" { ntsc() } else { pal() };
        Ok(model.into())
    }
}

fn one(src: &str) -> Scenario {
    let p = parse_feature(src);
    assert!(p.issues.is_empty(), "{:?}", p.issues);
    p.scenarios.into_iter().next().expect("a scenario")
}

fn run_on(t: &mut Fake, sc: &Scenario, placement: Placement) -> Result<RunResult> {
    let resolve = |p: &str| PathBuf::from(p);
    run::run(t, sc, &RunOptions { placement, captures: PathBuf::from("/caps/s"), resolve_medium: &resolve })
}

fn feature(steps: &str) -> String {
    format!("Scenario: s\n  Given a bare machine\n{steps}")
}

// ── T2 ───────────────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn t2_frames_are_the_machines_frames_and_do_not_drift() {
    for (g, frame) in [(pal(), 19_656u64), (ntsc(), 17_095)] {
        assert_eq!(g.cycles_per_frame(), frame);
        let steps: String = (0..1000).map(|_| "  When I wait 1 frames\n").collect();
        let sc = one(&feature(&format!("{steps}  Then $0400 is $12\n")));
        let model = g.model.clone();
        let mut t = Fake::new(g);
        let start = t.clk;
        let r = run_on(&mut t, &sc, Placement::default()).unwrap();
        // Each run stops up to 4 cycles past its target; the targets are absolute, so that never adds up.
        let want = start + 1000 * frame;
        assert!(r.end_cycle >= want && r.end_cycle < want + 5, "{model}: ended at {}, want {want}", r.end_cycle);
        assert_eq!(r.frame, frame);
    }
}

#[test]
fn t2_cycles_and_holds_are_absolute() {
    let sc = one(&feature(
        "  When I wait 1_000 cycles\n  And I hold joystick 2 fire for 3 frames\n  And I hold the keys \"L_SHIFT+A\" for 2 frames\n  \
         And I wait 7 cycles\n  Then $0400 is $12\n",
    ));
    let mut t = Fake::new(pal());
    t.step = 1;
    let start = t.clk;
    let r = run_on(&mut t, &sc, Placement::default()).unwrap();
    let f = 19_656;
    let joy = |d: &[&str]| Input::Joystick { port: 2, directions: d.iter().map(|s| s.to_string()).collect() };
    let key = |n: &str, down| Input::Key { name: n.into(), down };
    assert_eq!(
        t.inputs,
        vec![
            (start + 1000, joy(&["fire"])),
            (start + 1000 + 3 * f, joy(&[])),
            (start + 1000 + 3 * f, key("L_SHIFT", true)),
            (start + 1000 + 3 * f, key("A", true)),
            (start + 1000 + 5 * f, key("L_SHIFT", false)),
            (start + 1000 + 5 * f, key("A", false)),
        ]
    );
    assert_eq!(r.end_cycle, start + 1000 + 5 * f + 7);
}

#[test]
fn t2_typing_is_c64res_timing() {
    let sc = one(&feature("  When I type \"A{QUOTE}{RETURN}\"\n  Then $0400 is $12\n"));
    let mut t = Fake::new(pal());
    t.step = 1;
    let start = t.clk;
    let r = run_on(&mut t, &sc, Placement::default()).unwrap();
    let key = |n: &str, down| Input::Key { name: n.into(), down };
    // A, then " as SHIFT+2, then RETURN: 80 000 cycles down, 80 000 up, each.
    assert_eq!(
        t.inputs,
        vec![
            (start, key("A", true)),
            (start + 80_000, key("A", false)),
            (start + 160_000, key("2", true)),
            (start + 160_000, key("L_SHIFT", true)),
            (start + 240_000, key("2", false)),
            (start + 240_000, key("L_SHIFT", false)),
            (start + 320_000, key("RETURN", true)),
            (start + 400_000, key("RETURN", false)),
        ]
    );
    // max(4 frames, 3 keys * 160 000 + 2 frames).
    assert_eq!(r.end_cycle, start + 3 * 160_000 + 2 * 19_656);
}

// ── T3 ───────────────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn t3_checks_are_decided_after_the_steps_above_them() {
    let sc = one(&feature(
        "  Then $C000 is $00\n  When I wait 10 frames\n  Then $C000 is $2A\n  And the screen shows \"ready.\"\n  \
         And the screen shows \"SYNTAX\"\n  And the CPU is at $E5CD\n  And the intro plays\n  When I wait until $C001 is \
         $07 within 50 frames\n  Then $C001 is not $07\n  And $C000 is one of $01, $2A\n",
    ));
    let mut t = Fake::new(pal());
    let start = t.clk;
    t.writes = vec![(start + 5 * 19_656, 0xC000, 0x2A), (start + 30 * 19_656 + 100, 0xC001, 0x07)];
    let r = run_on(&mut t, &sc, Placement::default()).unwrap();
    let got: Vec<(usize, usize, bool)> = r.checks.iter().map(|c| (c.line, c.after_steps, c.pass)).collect();
    assert_eq!(got, vec![(3, 0, true), (5, 1, true), (6, 1, true), (7, 1, false), (8, 1, true), (11, 2, false), (12, 2, true)]);
    assert_eq!(r.checks[3].actual, "READY.");
    assert_eq!(r.checks[5].actual, "$07");
    assert_eq!(verdict_of(&r), Verdict::Fail);
    assert!(r.log.iter().any(|l| l.contains("after 21 frames")), "{:?}", r.log);
}

#[test]
fn t3_a_wait_that_never_happens_is_an_error_of_the_run() {
    let sc = one(&feature("  When I wait until the CPU reaches $0810 within 20 frames\n  Then $0400 is $12\n"));
    let mut t = Fake::new(pal());
    let err = run_on(&mut t, &sc, Placement::default()).unwrap_err().to_string();
    assert!(err.starts_with("\"the CPU reaches $0810\" did not happen within 20 frames (PC now $E5CD)"), "{err}");
    let mut t = Fake::new(pal());
    t.fetch = Some((t.clk + 3 * 19_656 + 17, 0x0810));
    let r = run_on(&mut t, &sc, Placement::default()).unwrap();
    assert_eq!(r.log[0], format!("0: I wait until the CPU reaches $0810 within 20 frames — after 3 frames (cycle {})", t.clk));
    let sc = one(&feature("  When I wait until the drive is idle within 20 frames\n  Then $0400 is $12\n"));
    let mut t = Fake::new(pal());
    t.busy = Some((t.clk + 2 * 19_656, t.clk + 6 * 19_656));
    assert!(run_on(&mut t, &sc, Placement::default()).is_ok());
}

#[test]
fn t3_windows_and_the_ultimate_checks() {
    let sc = one(&feature(
        "  When I wait 1 frames\n  Then $C000 is $00 throughout the next 10 frames\n  And $C000 is not $05 throughout the \
         next 10 frames at raster line 100\n  And the menu shows \"c64  machine\"\n  And the console shows \"boot ok\"\n",
    ));
    let mut t = Fake::new(pal());
    t.step = 1;
    t.writes = vec![(t.clk + 15 * 19_656, 0xC000, 0x05)];
    t.menu = "  C64 Machine  \n".into();
    t.console = "rv32: boot ok\n".into();
    let r = run_on(&mut t, &sc, Placement::default()).unwrap();
    let pass: Vec<bool> = r.checks.iter().map(|c| c.pass).collect();
    assert_eq!(pass, vec![true, false, true, true]);
    let failed = r.checks[1].failed_at.expect("where it failed");
    assert_eq!((failed.line, failed.raster_cycle), (100, 0));
    assert!(r.checks[1].actual.contains("$C000 is $05, wanted anything but $05"), "{}", r.checks[1].actual);
}

fn result(v: Verdict) -> ScenarioResult {
    ScenarioResult {
        file: PathBuf::from("x.feature"),
        line: 1,
        scenario: "s".into(),
        verdict: v,
        reason: None,
        checks: Vec::new(),
        unchecked: Vec::new(),
        model: None,
        elapsed_ms: 0,
        inputs: Vec::new(),
        series: Vec::new(),
        captures: Vec::new(),
        sweep: None,
    }
}

#[test]
fn t3_verdicts_and_exit_codes() {
    use Verdict::*;
    assert_eq!(verdict_of(&RunResult::default()), Unchecked);
    let r = |vs: &[Verdict]| vs.iter().map(|&v| result(v)).collect::<Vec<_>>();
    assert_eq!(exit_code(&r(&[Pass, Unchecked, Skip]), 0), 0);
    assert_eq!(exit_code(&r(&[Pass, Fail]), 0), 1);
    assert_eq!(exit_code(&r(&[Pass, Error]), 0), 1);
    assert_eq!(exit_code(&r(&[Error, Error]), 0), 2);
    assert_eq!(exit_code(&r(&[Pass]), 1), 2);
    assert_eq!(exit_code(&[], 0), 0);
    let text = super::report::render(&r(&[Pass, Error]), &["x.feature:3: nope".into()]);
    assert!(text.starts_with("PARSE     x.feature:3: nope\nPASS      x.feature:1  s  (0 checked, 0 unchecked, 0.0s)\nERROR     x.feature:1  s\n"), "{text}");
    assert!(text.ends_with("\n\n2 scenario(s): 1 pass, 0 fail, 0 unchecked, 0 skipped, 1 error; 1 line(s) did not parse"), "{text}");
}

// ── T6 ───────────────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn t6_offsets_are_c64res() {
    // node: inputOffsetFor({jitterSeed}, i, F) of C64RE e6849552 for the step indices 0, 1, 2, 5, 9.
    let want: [(i64, u64, [u64; 5]); 12] = [
        (0, 19656, [12509, 8282, 17935, 15230, 3229]),
        (0, 17095, [8648, 10310, 11734, 9146, 11783]),
        (1, 19656, [14849, 4697, 295, 9674, 5649]),
        (1, 17095, [1121, 3241, 13048, 16746, 2217]),
        (42, 19656, [10548, 17874, 3180, 13213, 3714]),
        (42, 17095, [7311, 8631, 15647, 3359, 8355]),
        (-7, 19656, [8473, 14456, 7168, 5307, 10396]),
        (-7, 17095, [439, 11037, 10184, 11794, 3077]),
        (123456789, 19656, [17417, 178, 8176, 14353, 1158]),
        (123456789, 17095, [5431, 2427, 2118, 508, 16186]),
        (2147483647, 19656, [1508, 2093, 11927, 11206, 9198]),
        (2147483647, 17095, [4121, 13299, 12668, 15353, 4570]),
    ];
    for (seed, frame, offs) in want {
        let p = Placement { offset: None, seed: Some(seed) };
        let got: Vec<u64> = [0, 1, 2, 5, 9].iter().map(|&i| input_offset_for(p, i, frame).unwrap()).collect();
        assert_eq!(got, offs, "seed {seed}, frame {frame}");
    }
    assert_eq!(mix32(0), mix32(0));
    assert_eq!(input_offset_for(Placement { offset: Some(123), seed: None }, 7, 19656), Some(123));
    assert_eq!(input_offset_for(Placement::default(), 0, 19656), None);
    assert_eq!(sweep_offsets(19656, 4), vec![0, 4914, 9828, 14742]);
    assert_eq!(sweep_offsets(17095, 7), vec![0, 2442, 4884, 7326, 9768, 12210, 14652]);
    assert!(sweep_refusal(1, Placement::default(), 1, 1).unwrap().contains("2 to 64 (got 1)"));
    assert!(sweep_refusal(4, Placement { offset: Some(1), seed: None }, 1, 1).unwrap().contains("chooses the offsets"));
    assert!(sweep_refusal(4, Placement::default(), 0, 1).unwrap().contains("at least one `Then`"));
    assert!(sweep_refusal(4, Placement::default(), 1, 0).unwrap().contains("press nothing"));
    assert_eq!(sweep_refusal(4, Placement::default(), 1, 1), None);
}

#[test]
fn t6_presses_land_at_their_cycle_and_are_listed() {
    let sc = one(&feature(
        "  When I wait 2 frames\n  And I hold joystick 2 up for 4 frames\n  And I start holding the key \"SPACE\"\n  \
         And I wait 1 frames\n  And I release the key \"SPACE\"\n  And I type \"A\"\n  Then $0400 is $12\n",
    ));
    let mut t = Fake::new(pal());
    t.step = 1;
    let start = t.clk;
    let f = 19_656;
    let seed = Placement { offset: None, seed: Some(42) };
    let r = run_on(&mut t, &sc, seed).unwrap();
    let off = |i| input_offset_for(seed, i, f).unwrap();
    let list: Vec<(usize, u64, u64, Option<u64>)> = r.inputs.iter().map(|i| (i.step, i.offset, i.press_at, i.release_at)).collect();
    let p1 = start + 2 * f + off(1);
    // The hold runs 4 frames from where the step began; the press and the release are at their own cycles.
    let s2 = start + 6 * f;
    let p2 = s2 + off(2);
    let s4 = s2 + f;
    let p4 = s4 + off(4);
    let s5 = s4 + f.max(1);
    assert_eq!(list[0], (1, off(1), p1, Some(p1 + 4 * f)));
    assert_eq!(list[1], (2, off(2), p2, None));
    assert_eq!(list[2], (4, off(4), p4, None));
    assert_eq!(list[3].0, 5);
    let at = |inp: &Input| t.inputs.iter().find(|(_, i)| i == inp).map(|(c, _)| *c);
    let joy = |d: &[&str]| Input::Joystick { port: 2, directions: d.iter().map(|s| s.to_string()).collect() };
    assert_eq!(at(&joy(&["up"])), Some(p1));
    assert_eq!(at(&joy(&[])), Some(p1 + 4 * f));
    assert_eq!(at(&Input::Key { name: "SPACE".into(), down: true }), Some(p2));
    assert_eq!(at(&Input::Key { name: "SPACE".into(), down: false }), Some(p4));
    let _ = s5;
    let text = super::report::format_inputs(&r.inputs).join("\n");
    assert!(text.contains(&format!("  step 1   +{:<6} pressed at cycle {p1}, released at {}   I hold joystick 2 up for 4 frames", off(1), p1 + 4 * f)), "{text}");
}

#[test]
fn t6_a_fixed_offset_moves_every_input() {
    let sc = one(&feature("  When I press the menu button\n  And I use the rocker \"up\"\n  Then $0400 is $12\n"));
    let mut t = Fake::new(pal());
    t.step = 1;
    let start = t.clk;
    let r = run_on(&mut t, &sc, Placement { offset: Some(100), seed: None }).unwrap();
    // 100 ms of the button at 985 248 Hz: 98 525 cycles; 200 ms of the rocker.
    let hold = 98_525;
    assert_eq!(
        t.inputs,
        vec![
            (start + 100, Input::MenuButton(true)),
            (start + 100 + hold, Input::MenuButton(false)),
            (start + hold + 100, Input::Rocker("up".into())),
        ]
    );
    assert_eq!(r.inputs.len(), 2);
    assert_eq!(r.inputs[1].release_at, Some(start + hold + 100 + 197_050));
}
