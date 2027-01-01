//! Verdicts, exit codes and the printed result, as C64RE's src/scenario/feature-run.ts and src/reel/probe-report.ts
//! (e6849552) give them.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::gherkin::{check_json, series_read_json};
use super::run::{CheckResult, InputRecord, RunResult, SeriesResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    Unchecked,
    Skip,
    Error,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Unchecked => "UNCHECKED",
            Verdict::Skip => "SKIP",
            Verdict::Error => "ERROR",
        }
    }
}

/// One run of a sweep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SweepRun {
    pub offset: u64,
    pub verdict: Verdict,
    pub checks: Vec<CheckResult>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sweep {
    pub count: u64,
    pub runs: Vec<SweepRun>,
    pub first_failing: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioResult {
    pub file: PathBuf,
    pub line: usize,
    pub scenario: String,
    pub verdict: Verdict,
    pub reason: Option<String>,
    pub checks: Vec<CheckResult>,
    pub unchecked: Vec<(usize, String)>,
    pub model: Option<String>,
    pub elapsed_ms: u64,
    pub inputs: Vec<InputRecord>,
    pub series: Vec<SeriesResult>,
    pub captures: Vec<PathBuf>,
    pub sweep: Option<Sweep>,
}

/// C64RE `verdictOf` for a run that finished (a wait that timed out is an error of the run, as C64RE's plain runs
/// have it: no `waitTimeoutIsFailure`).
pub fn verdict_of(run: &RunResult) -> Verdict {
    if run.checks.iter().any(|c| !c.pass) {
        Verdict::Fail
    } else if run.checks.is_empty() {
        Verdict::Unchecked
    } else {
        Verdict::Pass
    }
}

/// The verdict of one sweep run: C64RE's sweep has no UNCHECKED (a sweep needs a check).
pub fn sweep_verdict(run: &RunResult) -> Verdict {
    if run.checks.iter().any(|c| !c.pass) {
        Verdict::Fail
    } else {
        Verdict::Pass
    }
}

/// 2 with a parse error or when every scenario errored; 0 when all passed, were unchecked or skipped; else 1.
pub fn exit_code(results: &[ScenarioResult], parse_errors: usize) -> i32 {
    if parse_errors > 0 || (!results.is_empty() && results.iter().all(|r| r.verdict == Verdict::Error)) {
        return 2;
    }
    let fine = |r: &ScenarioResult| matches!(r.verdict, Verdict::Pass | Verdict::Unchecked | Verdict::Skip);
    if results.iter().all(fine) {
        0
    } else {
        1
    }
}

/// A path relative to the current directory when it lies inside it, else as given.
pub fn rel(p: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    match p.strip_prefix(&cwd) {
        Ok(r) if !r.as_os_str().is_empty() => r.display().to_string(),
        _ => p.display().to_string(),
    }
}

fn failed_line(c: &CheckResult) -> String {
    format!("line {}: {} — got {}", c.line, c.text, c.actual)
}

pub fn format_inputs(inputs: &[InputRecord]) -> Vec<String> {
    if inputs.is_empty() {
        return Vec::new();
    }
    let mut out = vec!["input offsets (cycles past the point each step would have pressed at — give the same \
                        input_offset_cycles or jitter_seed to replay exactly):"
        .to_string()];
    for i in inputs {
        let release = i.release_at.map_or(String::new(), |r| format!(", released at {r}"));
        out.push(format!(
            "  step {:<3} +{:<6} pressed at cycle {}{release}   {}",
            i.step, i.offset, i.press_at, i.text
        ));
    }
    out
}

pub fn format_series(s: &SeriesResult) -> Vec<String> {
    let head: Vec<&str> = s.reads.iter().map(|r| r.label.as_str()).collect();
    let widths: Vec<usize> = s.reads.iter().zip(&head).map(|(r, h)| h.chars().count().max(r.len * 3 - 1)).collect();
    let n = s.rows.len();
    let what = if n <= 1 { "nothing changed".to_string() } else { format!("{} change{}", n - 1, if n == 2 { "" } else { "s" }) };
    let mut lines = vec![
        format!(
            "series: {} — {} frames{}, sampled at raster line {}; {} samples, {n} of them rows ({what})",
            head.join(", "),
            s.frames,
            if s.every_frames > 1 { format!(", every {}", s.every_frames) } else { String::new() },
            s.line,
            s.samples
        ),
        format!(
            "  {:<6} {:<10} {:<5} {:<4} {}",
            "frame",
            "cycle",
            "line",
            "cyc",
            head.iter().zip(&widths).map(|(h, w)| format!("{h:<w$}")).collect::<Vec<_>>().join("  ")
        ),
    ];
    for r in &s.rows {
        let mut off = 0;
        let cells: Vec<String> = s
            .reads
            .iter()
            .zip(&widths)
            .map(|(rd, w)| {
                let cell = r.bytes[off..off + rd.len].iter().map(|b| format!("${b:02X}")).collect::<Vec<_>>().join(" ");
                off += rd.len;
                format!("{cell:<w$}")
            })
            .collect();
        let seen = match r.seen_frame {
            Some(f) if f != r.frame => format!("   (first seen in frame {f})"),
            _ => String::new(),
        };
        lines.push(format!("  {:<6} {:<10} {:<5} {:<4} {}{seen}", r.frame, r.c64_cycles, r.line, r.cycle, cells.join("  ")));
    }
    lines
}

/// `renderScenario` for a scenario without variants.
pub fn render_scenario(r: &ScenarioResult) -> Vec<String> {
    let mut out = Vec::new();
    let tally = match r.verdict {
        Verdict::Pass | Verdict::Fail | Verdict::Unchecked => format!(
            "  ({} checked, {} unchecked, {:.1}s)",
            r.checks.len(),
            r.unchecked.len(),
            r.elapsed_ms as f64 / 1000.0
        ),
        _ => String::new(),
    };
    out.push(format!("{:<9} {}:{}  {}{tally}", r.verdict.name(), rel(&r.file), r.line, r.scenario));
    if let Some(reason) = &r.reason {
        out.push(format!("          {reason}"));
    }
    if let Some(sweep) = &r.sweep {
        for w in &sweep.runs {
            let mut line = format!("          offset {:<6} {}", w.offset, w.verdict.name());
            match &w.error {
                Some(e) => line.push_str(&format!("  {e}")),
                None => {
                    for c in w.checks.iter().filter(|c| !c.pass) {
                        line.push_str(&format!("\n            {}", failed_line(c)));
                    }
                }
            }
            out.push(line);
        }
        if let Some(f) = sweep.first_failing {
            out.push(format!("          first failing offset: {f} (replay: --input-offset {f})"));
        }
    } else {
        for c in r.checks.iter().filter(|c| !c.pass) {
            out.push(format!("          {}", failed_line(c)));
        }
    }
    for i in format_inputs(&r.inputs) {
        out.push(format!("          {i}"));
    }
    for s in &r.series {
        for l in format_series(s) {
            out.push(format!("          {l}"));
        }
    }
    for c in &r.captures {
        out.push(format!("          capture {}", rel(c)));
    }
    for (line, text) in &r.unchecked {
        out.push(format!("          ? line {line}: {text}"));
    }
    out
}

pub fn render_summary(results: &[ScenarioResult], parse_errors: usize) -> String {
    let count = |v: Verdict| results.iter().filter(|r| r.verdict == v).count();
    let mut s = format!(
        "{} scenario(s): {} pass, {} fail, {} unchecked, {} skipped, {} error",
        results.len(),
        count(Verdict::Pass),
        count(Verdict::Fail),
        count(Verdict::Unchecked),
        count(Verdict::Skip),
        count(Verdict::Error)
    );
    if parse_errors > 0 {
        s.push_str(&format!("; {parse_errors} line(s) did not parse"));
    }
    s
}

/// The whole answer as the command line prints it.
pub fn render(results: &[ScenarioResult], parse_errors: &[String]) -> String {
    let mut lines: Vec<String> = parse_errors.iter().map(|e| format!("PARSE     {e}")).collect();
    lines.extend(results.iter().flat_map(render_scenario));
    lines.push(String::new());
    lines.push(render_summary(results, parse_errors.len()));
    lines.join("\n")
}

pub fn check_result_json(c: &CheckResult) -> Value {
    let mut v = json!({
        "check": check_json(&c.check),
        "afterSteps": c.after_steps,
        "text": c.text,
        "line": c.line,
        "pass": c.pass,
        "actual": c.actual,
        "cycle": c.cycle,
    });
    if let Some(f) = c.failed_at {
        v["failedAt"] = json!({ "frame": f.frame, "cycle": f.cycle, "line": f.line, "rasterCycle": f.raster_cycle });
    }
    v
}

fn input_json(i: &InputRecord) -> Value {
    let mut v = json!({ "step": i.step, "text": i.text, "offset": i.offset, "pressAt": i.press_at });
    if let Some(r) = i.release_at {
        v["releaseAt"] = json!(r);
    }
    v
}

fn series_json(s: &SeriesResult) -> Value {
    json!({
        "step": s.step,
        "text": s.text,
        "reads": s.reads.iter().map(series_read_json).collect::<Vec<_>>(),
        "everyFrames": s.every_frames,
        "frames": s.frames,
        "line": s.line,
        "startCycle": s.start_cycle,
        "endCycle": s.end_cycle,
        "rows": s.rows.iter().map(|r| {
            let mut v = json!({ "frame": r.frame, "c64Cycles": r.c64_cycles, "line": r.line, "cycle": r.cycle, "bytes": r.bytes });
            if let Some(f) = r.seen_frame {
                v["seenFrame"] = json!(f);
            }
            v
        }).collect::<Vec<_>>(),
        "samples": s.samples,
        "changes": s.changes,
    })
}

pub fn scenario_result_json(r: &ScenarioResult) -> Value {
    let mut v = json!({
        "file": r.file.display().to_string(),
        "line": r.line,
        "scenario": r.scenario,
        "verdict": r.verdict.name(),
        "checks": r.checks.iter().map(check_result_json).collect::<Vec<_>>(),
        "unchecked": r.unchecked.iter().map(|(line, text)| json!({ "line": line, "text": text })).collect::<Vec<_>>(),
        "elapsedMs": r.elapsed_ms,
    });
    if let Some(reason) = &r.reason {
        v["reason"] = json!(reason);
    }
    if let Some(m) = &r.model {
        v["model"] = json!(m);
    }
    if !r.inputs.is_empty() {
        v["inputs"] = r.inputs.iter().map(input_json).collect();
    }
    if !r.series.is_empty() {
        v["series"] = r.series.iter().map(series_json).collect();
    }
    if !r.captures.is_empty() {
        v["captures"] = r.captures.iter().map(|c| json!(c.display().to_string())).collect();
    }
    if let Some(s) = &r.sweep {
        let runs: Vec<Value> = s
            .runs
            .iter()
            .map(|w| {
                let mut v = json!({
                    "offset": w.offset,
                    "verdict": w.verdict.name(),
                    "checks": w.checks.iter().map(check_result_json).collect::<Vec<_>>(),
                });
                if let Some(e) = &w.error {
                    v["error"] = json!(e);
                }
                v
            })
            .collect();
        let pass = s.runs.iter().filter(|w| w.verdict == Verdict::Pass).count();
        let fail = s.runs.iter().filter(|w| w.verdict == Verdict::Fail).count();
        let error = s.runs.iter().filter(|w| w.verdict == Verdict::Error).count();
        let mut sj = json!({ "count": s.count, "pass": pass, "fail": fail, "error": error, "runs": runs });
        if let Some(f) = s.first_failing {
            sj["firstFailing"] = json!(f);
        }
        v["sweep"] = sj;
    }
    v
}

/// `{parseErrors, results, exitCode}`, the document `--json` prints.
pub fn run_json(results: &[ScenarioResult], parse_errors: &[String], exit_code: i32) -> Value {
    json!({
        "parseErrors": parse_errors,
        "results": results.iter().map(scenario_result_json).collect::<Vec<_>>(),
        "exitCode": exit_code,
    })
}
