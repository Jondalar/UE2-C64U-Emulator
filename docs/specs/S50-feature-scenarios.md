# S50 — Scenarios: C64RE's feature files run in ue2emu

**Status:** BUILT (2027-01-01), released in 0.9.0, D1-D6 with Alex; T1-T7 pass, T5 watched by Alex. Usage and vocabulary:
`docs/status/scenarios.md`.
**Repo:** UE2 (u64-emulator), standalone. C64RE can adopt the Ultimate extensions later; nothing here changes C64RE or
TRX64.
**Reference (the dialect):** C64ReverseEngineeringMCP `e6849552` (2026-12-26):
- `src/project-knowledge/scenario-gherkin.ts`: `parseFeature` (:955-1205), `parseStep` (:699-942), `parseCheck`
  (:114-186), `KEY_TOKENS`.
- `src/project-knowledge/scenario-vocabulary.ts`: every form with a sample that must parse.
- `src/reel/run-sandbox.ts` (:472-625, :698-884): what a step does to the machine and when a check is decided.
- `src/scenario/feature-run.ts`: verdicts and exit codes (:338, :533).

**Origin:** Alex, 2027-01-01. A PETSCII Fighter run was written as a `.ctl` script with a generator shell script,
because the control language has no loop, no frame time and no checks. "Magst Du das mal gleichziehen … mit C64RE /
TRX64 und der Scripting-Logik da" — and then "mach das mal standalone, C64RE kann ja immer noch nachziehen".

---

## §1 The problem

- **P1 Two dialects for one job.** C64RE writes scenarios as Gherkin `.feature` files with a fixed vocabulary
  (frames, cycles, key and joystick holds, waits on a state, memory checks). ue2emu has only its control language
  (`control.rs`): milliseconds, no checks beyond `expect*`, no verdict. A scenario written for one cannot run on the
  other.
- **P2 No verdict.** A `.ctl` script either runs to its end or stops at a failed `expect`. There is no PASS/FAIL per
  scenario, no check of a memory value or the PC, and no UNCHECKED for a line nobody can judge.
- **P3 Milliseconds, not the C64's time.** A hold of 80 ms is 4.01 PAL frames. A game that reads the stick once a
  frame sees a hold as the number of frames it spans, so the same script lands differently on PAL and NTSC.
- **P4 No Ultimate steps anywhere.** Neither C64RE's nor TRX64's scenarios know the menu button, the overlay's text,
  the firmware console, the USB stick or the REU.

TRX64 has no Gherkin. Its own scenario format is JSON with cycle-stamped inputs (`trx64-core/src/scenario_player.rs`,
`runtime/scenario_*`). C64RE does not use it for features. C64RE's dialect is therefore the one to match.

## §2 Scenarios — what proves it is solved

```gherkin
Scenario: a C64RE feature runs unchanged
  Given a feature file that C64RE's parser accepts and that uses only the built steps
  When  ue2emu runs it
  Then  each scenario ends PASS, FAIL, UNCHECKED, SKIP or ERROR as C64RE would decide it
  And   the exit code is 0, 1 or 2 by C64RE's rule

Scenario: a line C64RE refuses is refused
  Given a feature with a Background, an Outline, a tag, a table or a hold that is never released
  When  ue2emu parses it
  Then  it is a parse error naming the line, and nothing runs

Scenario: the PETSCII Fighter run is a feature
  Given the game's folder as a USB stick, firmware 1.2.1 and its settings
  When  the feature loads the REU, runs the game, joins as P1 and fights 2 minutes
  Then  it passes, with a picture every 10 s, and "ROUND" on the screen at its end
```

| # | Solves | Scenario | Test |
|---|---|---|---|
| T1 | P1 | Every `sample` of C64RE's `VOCABULARY` for a built form parses to the same step; every refused construct is a parse error with its line | `scenario::tests` |
| T2 | P1, P3 | Waits and holds run to absolute C64 cycle targets: N frames = N × the machine's frame (19656 PAL, 17095 NTSC cycles), no drift over 1000 steps | `scenario::tests` against a fake target |
| T3 | P2 | Checks decided after the steps above them; verdicts and exit codes as `feature-run.ts` | `scenario::tests` |
| T4 | P1-P4 | A feature against the booted firmware (Gideon's 3.16 on a U64-II): READY., a typed line, a memory check, a PC breakpoint, a capture, the model set and switched | `scripts/smoke-scenario.sh`, part of `scripts/gate.sh` |
| T5 | all | The PETSCII Fighter feature (`run/pfu/`) | by hand, with Alex |
| T6 | D6 | `--input-offset`, `--jitter-seed`, `--sweep`: the offsets `input-offset.ts` computes (murmur3 finaliser, per step index), presses scheduled at the cycle, listed in the result | `scenario::tests` |
| T7 | D5 | `emu_scenario` runs a feature and returns its verdicts | `scripts/mcp-smoke.py` |

## §3 Proposal

- **Dialect.** `parseFeature`'s rules, ported to Rust line for line: `Feature:` a title, `Scenario:`, Given/When/Then/And,
  whole-line headers `# model:`, `# targets:`, `# mask:`, `# by:`, trailing quote-aware comments. A When/And line is a
  step when `parseStep` knows it, else a criterion. A Then nobody can decide is UNCHECKED. The same refusals.
- **Time.** Frames and cycles are the C64's, from TRX64's clock. Every advance runs to an absolute cycle target. Input
  holds are timed in C64 cycles, not in ms. A feature without a C64 (`--c64 none`) is refused.
- **Steps, predicates, checks built** (C64RE's forms, same words): wait N frames / cycles; type with `{RETURN}`,
  `{QUOTE}`, `{SPACE}`, `{CLEAR}`; hold keys for N frames; start holding / release a key; hold joystick for N frames;
  start holding / release a joystick; wait until the drive is idle, the screen is still for N frames, the CPU reaches
  $X, the screen shows "T", "region" shows "T", "region" changes, $A is $V — within N frames; capture "label";
  insert / swap in a medium; read a series; checks $A[@lens] is / is not / is one of, … throughout the next N frames,
  the CPU is at $X, the screen shows "T"; `Given a bare machine`, `Given the region … covers …`.
- **Run shape.** `ue2emu scenario <file|dir> [--scenario NAME] [--json]` with every `run` option for the machine
  (firmware, board, flash, settings, USB). Each scenario gets a fresh machine from the same start; the flash file is
  read, never written. Window and sound as with `run` (Alex, 2027-01-01): without `--headless` a window follows each
  scenario's machine in turn, with the speakers on, and closes when the run is over (closed by hand, it stops the run
  and the scenarios left end as ERROR); with `--headless` there is no window and the speakers stay off unless
  `--audio on`. `--audio-wav` writes its file either way. `emu_scenario` and the smoke run headless.
- **Verdict.** Per check: pass/fail, the value found, the cycle. Per scenario: PASS / FAIL / UNCHECKED / SKIP / ERROR.
  Exit 0 all passed, 1 a failure, 2 a parse error or every run errored. Text, or JSON with `--json`.

## §4 Decisions

- **D1 What of C64RE is not built — decided (Alex, 2027-01-01).** Not the machine-state forms — `Given the snapshot`, `Given the mark`,
  `I set the anchor` (ue2emu has no snapshot of the whole machine: the ARM, the firmware's DDR and the C64) — and not
  C64RE's project layer: `variant … assembles/loads`, `the baseline fails/passes`, `equals the accepted baseline`,
  `Given the region "n"` from the project store. Each is a parse error that says it is C64RE's.
- **D2 How a medium gets in — decided (Alex, 2027-01-01): the firmware's REST API.** `Given the medium|disk|cart
  "x"` and `I insert|swap in the disk "x"` go through the firmware as on the board: a PRG by `POST /v1/runners:run_prg`,
  a CRT by `POST /v1/runners:run_crt`, a D64/D81 by `drives/a:mount` (the upload forms). The runner switches on
  `--net user` with a host port forward to the firmware's port 80 itself. A firmware without REST fails the Given with
  the reason. The REU image is the firmware's "REU Preload" setting in a `.cfg`, not a step.
- **D3 The Ultimate's extension forms — decided (Alex, 2027-01-01).** `I press the menu button` (`button`; with
  `--trx-io` the rocker's up), `I use the rocker "up|up-long|down|down-long"`, the predicate and check `the menu shows
  "T"` (the overlay's text, `text_dump`) and `the console shows "T"` (the firmware console since power-on).
  `I capture "label"` writes `<captures>/<scenario>/<label>.png`, the folder from `--captures DIR`, else `captures/`
  beside the feature file. Keys in the menu are C64 matrix keys: C64RE's key steps. Firmware, board, settings and USB
  are `run`'s options. C64RE does not know these forms and would read them as unchecked criteria; when it adopts
  them it must take or refuse them.
- **D4 Model — decided (Alex, 2027-01-01): set, not refused.** `# model: c64-pal|c64-ntsc` sets the firmware's
  "System Mode" (U64 Specific Settings, `u64_config.cc:353`) to PAL or NTSC over REST before the scenario's Given;
  `the machine switches to …` does the same mid-run. The firmware applies it at once (`u64_config.cc:1135`, the PLLs),
  so the switch lands when the firmware writes the video format, not at a frame boundary as in C64RE. Other C64RE
  model names are refused; PAL-60 and NTSC-50 stay the `.cfg`'s.
- **D5 An MCP tool — decided (Alex, 2027-01-01).** `ue2-mcp` gets `emu_scenario`: it runs a feature file (or one
  scenario of it) in an emulator of its own with the machine options `emu_start` takes, and returns the verdict per
  scenario and per check, as C64RE's `runtime_feature_run` does, so an LLM can use it at once. The `.ctl` language stays
  as it is beside features.
- **D6 Input placement — decided (Alex, 2027-01-01).** `--input-offset N`, `--jitter-seed S` and `--sweep K` as C64RE
  has them (`src/reel/input-offset.ts`, Spec 899): one of offset and seed, not both; a seeded offset is
  `mix32(mix32(seed) ^ (index + 1) * 0x27d4eb2f) % frame` per input step; a sweep runs each scenario K times with the
  offsets `i * frame / K`. Every input step's offset, press cycle and release cycle are in the result, so a failing run
  can be repeated exactly. Inputs are scheduled at C64 cycles for this and for frame-timed holds.

## §5 Built (2027-01-01)

Code: `crates/ue2emu/src/scenario/` (`gherkin` the notation, `run` the steps and checks over a `Target`, `live` the
emulator target and the run loop's side, `rest`, `offset`, `report`). The C64 side: `Trx64Backend::monitor_run_standing`
(a stop at an address on which the whole C64 stands) and `Machine::sync_c64` (the C64 brought to the machine's clock
after each slice). `ue2-mcp`: `emu_scenario`.

| Test | Run | Result |
|---|---|---|
| T1 | `scenario::tests::t1_*` against `crates/ue2emu/src/scenario/c64re-golden.json` (`scripts/scenario-golden.mjs` on C64RE e6849552: every `VOCABULARY` sample wrapped as C64RE's smoke-814 does, plus 26 refusals and forms) | 64 cases equal; the 4 D1 samples are parse errors that say they are C64RE's |
| T2 | `scenario::tests::t2_*` | 1000 one-frame waits end within 4 cycles of start + 1000 × 19656 (PAL) and × 17095 (NTSC); holds and typing at their exact cycles |
| T3 | `scenario::tests::t3_*` | checks decided after the steps above them; verdicts and exit codes as `feature-run.ts` |
| T4 | `scripts/smoke-scenario.sh` on Gideon's 3.16 (U64-II, an erased flash, which starts in NTSC), in `scripts/gate.sh` | 3 PASS (READY., a typed line, POKE and a memory check also over 20 frames, the console; a PRG by REST under `# model: c64-pal`, a PC stop, a capture; the menu button and `the menu shows`, then a switch to PAL), one unchecked line; a failed check exits 1; `--sweep 2` passes; the rocker without `--trx-io` exits 2; a bad line exits 2 and runs nothing |
| T5 | `run/pfu/pfu-fight.feature` headless at `--speed max` (by the builder) | PASS: 4 checked, 1 unchecked, 17 captures, 119 s wall, flash file unchanged. With the window and sound at real time, watched by Alex (2027-01-01): PASS, exit 0 |
| T6 | `scenario::tests::t6_*` | C64RE's offsets for 6 seeds × 2 frame lengths (from `dist/reel/input-offset.js`); presses and releases at their cycles and listed |
| T7 | `scripts/mcp-smoke.py` | `emu_scenario` PASS, exit code 0 |

Found while building, not in the decisions above:
- **The REST service on 1.2.1.** Commodore's C64U 1.2.1 ships "Web Remote Control Service" disabled, so D2's media
  could not go in. The runner enables it in the scratch flash, in a `.cfg` after the user's; the user's flash file is
  not changed. Kept so (Alex, 2027-01-01): the runner switches it on, not the person.
- **D4's timing.** The firmware writes the video format at once, but the bridge switches the C64 at the next frame
  boundary after the write (S25 §2). The switch lands within a frame of the write, not on it.
- **C64RE's bitmap test.** C64RE refuses screen text when TRX64's mode number has `(mode & 3) == 2`, which is
  extended-colour text. ue2emu refuses in a bitmap mode (`$D011` bit 5), as §3 says.
- **`When branch "x" runs for N frames`** is C64RE's variant layer too; it is refused as C64RE's like D1's forms.
- **Regions.** C64RE's feature runs refuse region predicates (`run-sandbox.ts`); ue2emu answers them as C64RE's
  capture runs do (`run-scenario.ts`), since §3 builds them.
- **`the menu shows`** reads the overlay's text only while the overlay is on the picture: a closed menu leaves its
  text in the text RAM.
- **The rocker** needs `--trx-io`, as the control language's `rocker`; without it the step is an error.
- **A medium at the start** runs at the BASIC prompt. A game that needs the REU preload first (PETSCII Fighter) waits
  for the console line and puts its PRG in with `I insert the disk "x.prg"`.
