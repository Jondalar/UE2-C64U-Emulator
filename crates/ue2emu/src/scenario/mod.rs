//! `ue2emu scenario`: C64RE's Gherkin `.feature` files, with the Ultimate's steps, each scenario on a fresh machine
//! (docs/specs/S50-feature-scenarios.md; usage and vocabulary: docs/status/scenarios.md).
//!
//! - `gherkin`: the notation, C64RE's parser ported rule for rule.
//! - `run`: what each step does and when each check is decided, over the `run::Target` trait.
//! - `live`: the target on an emulator, and the run loop's side of it.
//! - `rest`: media and the System Mode through the firmware's REST API.
//! - `offset`: input placement (`--input-offset`, `--jitter-seed`, `--sweep`).
//! - `report`: verdicts, exit codes, text and JSON.

pub mod gherkin;
pub mod live;
pub mod offset;
pub mod report;
pub mod rest;
pub mod run;
pub mod screen;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Result};

use gherkin::{Origin, Scenario};
use offset::Placement;
use report::{ScenarioResult, Sweep, SweepRun, Verdict};

pub struct Options {
    pub paths: Vec<PathBuf>,
    pub scenario: Option<String>,
    pub json: bool,
    pub captures: Option<PathBuf>,
    pub placement: Placement,
    pub sweep: Option<u64>,
}

/// The `.feature` files under `path`, a directory searched recursively in name order.
fn feature_files(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        bail!("no such file or directory: {}", path.display());
    }
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut entries: Vec<_> = std::fs::read_dir(path)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    let mut out = Vec::new();
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            out.extend(feature_files(&p)?);
        } else if p.extension().is_some_and(|x| x == "feature") {
            out.push(p);
        }
    }
    Ok(out)
}

/// A file or folder name from a scenario's name.
fn folder_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || "-_. ".contains(c) { c } else { '_' }).collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() {
        "scenario".into()
    } else {
        s
    }
}

/// What the scenarios need from `main`: a fresh machine per run.
pub trait Machines {
    fn start(&self) -> Result<live::Live>;
}

impl Machines for crate::MachineSetup {
    fn start(&self) -> Result<live::Live> {
        live::Live::start(self.cfg.clone(), self.opts.clone(), |cfg| self.apply_c64_roms(cfg))
    }
}

/// The machines of a run with a window: each one goes on the window's stage as it starts. Once the window was closed
/// by hand no machine starts, so the scenarios left end as ERROR.
pub struct Staged<'a> {
    pub setup: &'a crate::MachineSetup,
    pub stage: crate::window::Stage,
}

impl Machines for Staged<'_> {
    fn start(&self) -> Result<live::Live> {
        if self.stage.closed() {
            bail!("the window was closed");
        }
        let live = self.setup.start()?;
        if let Some(shown) = live.shown() {
            self.stage.show(shown);
        }
        Ok(live)
    }
}

/// One run of a scenario on a fresh machine: booted, the medium in, the steps; the result and the frame length.
fn run_once(machines: &dyn Machines, sc: &Scenario, medium: Option<&Path>, opts: &run::RunOptions) -> Result<(run::RunResult, Vec<String>)> {
    let mut m = machines.start()?;
    let booted = m.boot(sc, medium);
    let result = booted.and_then(|()| run::run(&mut m, sc, opts));
    let log = std::mem::take(&mut m.log);
    m.stop();
    result.map(|r| (r, log))
}

fn scenario_result(file: &Path, sc: &Scenario) -> ScenarioResult {
    ScenarioResult {
        file: file.to_path_buf(),
        line: sc.line,
        scenario: sc.name.clone(),
        verdict: Verdict::Error,
        reason: None,
        checks: Vec::new(),
        unchecked: sc.criteria.iter().filter(|c| c.check.is_none()).map(|c| (c.line, c.text.clone())).collect(),
        model: sc.model.clone(),
        elapsed_ms: 0,
        inputs: Vec::new(),
        series: Vec::new(),
        captures: Vec::new(),
        sweep: None,
    }
}

/// One scenario: its medium resolved, then a run, or a sweep of runs.
fn run_scenario(machines: &dyn Machines, file: &Path, sc: &Scenario, o: &Options) -> ScenarioResult {
    let started = Instant::now();
    let mut out = scenario_result(file, sc);
    let here = file.parent().unwrap_or(Path::new("."));
    let resolve = |named: &str| -> PathBuf {
        let p = Path::new(named);
        if p.is_absolute() {
            return p.to_path_buf();
        }
        let beside = here.join(p);
        if beside.exists() {
            beside
        } else {
            std::env::current_dir().unwrap_or_default().join(p)
        }
    };
    let medium = match &sc.origin {
        Origin::Bare => None,
        Origin::Medium { path } => Some(resolve(path)),
    };
    if let Some(m) = medium.as_ref().filter(|m| !m.exists()) {
        out.reason = Some(format!("no such medium: {}", m.display()));
        return out;
    }
    let captures = o.captures.clone().unwrap_or_else(|| here.join("captures")).join(folder_name(&sc.name));
    let opts = |placement| run::RunOptions { placement, captures: captures.clone(), resolve_medium: &resolve };
    let finish = |mut out: ScenarioResult| {
        out.elapsed_ms = started.elapsed().as_millis() as u64;
        out
    };

    let Some(count) = o.sweep else {
        match run_once(machines, sc, medium.as_deref(), &opts(o.placement)) {
            Ok((r, _log)) => {
                out.verdict = report::verdict_of(&r);
                out.model = Some(r.model.clone());
                (out.checks, out.inputs, out.series, out.captures) = (r.checks, r.inputs, r.series, r.captures);
            }
            Err(e) => out.reason = Some(format!("{e:#}")),
        }
        return finish(out);
    };

    let checks = sc.criteria.iter().filter(|c| c.check.is_some()).count();
    let inputs = sc.steps.iter().filter(|s| s.is_input()).count();
    if let Some(why) = offset::sweep_refusal(count, o.placement, checks, inputs) {
        out.reason = Some(why);
        return finish(out);
    }
    // The first run, at offset 0, tells the frame length; the rest follow at i × frame / K.
    let mut runs = Vec::new();
    let mut frame = None;
    let mut i = 0;
    while i < count {
        let off = frame.map_or(0, |f| offset::sweep_offsets(f, count)[i as usize]);
        let placement = Placement { offset: Some(off), seed: None };
        let run = match run_once(machines, sc, medium.as_deref(), &opts(placement)) {
            Ok((r, _)) => {
                frame.get_or_insert(r.frame);
                out.model.get_or_insert_with(|| r.model.clone());
                SweepRun { offset: off, verdict: report::sweep_verdict(&r), checks: r.checks, error: None }
            }
            Err(e) => SweepRun { offset: off, verdict: Verdict::Error, checks: Vec::new(), error: Some(format!("{e:#}")) },
        };
        runs.push(run);
        if frame.is_none() {
            // The machine never ran far enough to say its frame: the other offsets cannot be placed.
            break;
        }
        i += 1;
    }
    let fail = runs.iter().filter(|r| r.verdict == Verdict::Fail).count();
    let error = runs.iter().filter(|r| r.verdict == Verdict::Error).count();
    let first_bad = runs.iter().find(|r| r.verdict == Verdict::Fail).or_else(|| runs.iter().find(|r| r.verdict == Verdict::Error));
    out.checks = first_bad.map_or_else(|| runs.first().map(|r| r.checks.clone()).unwrap_or_default(), |r| r.checks.clone());
    out.verdict = if fail > 0 {
        Verdict::Fail
    } else if error > 0 {
        Verdict::Error
    } else {
        Verdict::Pass
    };
    if error > 0 && fail == 0 {
        let why = first_bad.and_then(|r| r.error.clone()).unwrap_or_else(|| "?".into());
        out.reason = Some(format!("{error} offset(s) did not finish or were stopped: {why}"));
    }
    let first_failing = runs.iter().find(|r| r.verdict == Verdict::Fail).map(|r| r.offset);
    out.sweep = Some(Sweep { count, runs, first_failing });
    finish(out)
}

/// The whole command: parse every file, run what parsed, print, and the exit code.
pub fn main(o: &Options, machines: &dyn Machines) -> Result<i32> {
    if let Some(why) = offset::refusal(o.placement.offset, o.placement.seed) {
        bail!(why);
    }
    let mut files = Vec::new();
    for p in &o.paths {
        files.extend(feature_files(p)?);
    }
    if files.is_empty() {
        bail!("no .feature files under {}", o.paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
    }
    let mut parse_errors = Vec::new();
    let mut work = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).map_err(|e| anyhow::anyhow!("read {}: {e}", file.display()))?;
        let parsed = gherkin::parse_feature(&text);
        for i in &parsed.issues {
            parse_errors.push(format!("{}:{}: {}", report::rel(file), i.line, i.message));
        }
        // S50 §2: a feature with a line that does not parse runs nothing (C64RE runs the scenarios that did parse).
        if !parsed.issues.is_empty() {
            continue;
        }
        for sc in parsed.scenarios {
            if o.scenario.as_ref().is_some_and(|want| !sc.name.to_lowercase().contains(&want.to_lowercase())) {
                continue;
            }
            work.push((file.clone(), sc));
        }
    }
    let mut results = Vec::new();
    for (file, sc) in &work {
        if !o.json {
            eprintln!("scenario: {}:{}  {}", report::rel(file), sc.line, sc.name);
        }
        results.push(run_scenario(machines, file, sc, o));
    }
    let code = report::exit_code(&results, parse_errors.len());
    if o.json {
        println!("{}", serde_json::to_string_pretty(&report::run_json(&results, &parse_errors, code))?);
    } else {
        println!("{}", report::render(&results, &parse_errors));
    }
    Ok(code)
}
