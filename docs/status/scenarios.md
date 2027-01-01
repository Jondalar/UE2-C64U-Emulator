# Scenarios: C64RE's feature files in ue2emu (S50)

`ue2emu scenario` runs Gherkin `.feature` files in C64RE's notation, plus the Ultimate's own steps. Every scenario
runs on a fresh machine, timed in C64 cycles, and ends with a verdict. Spec: `docs/specs/S50-feature-scenarios.md`.
Code: `crates/ue2emu/src/scenario/`.

## Usage

```sh
ue2emu scenario <file|dir>... [--scenario NAME] [--json] [--captures DIR] \
    [--input-offset N | --jitter-seed S | --sweep K] [every `run` option for the machine]
```

- **Files.** A directory is searched for `.feature` files, recursively, in name order. `--scenario NAME` keeps the
  scenarios whose name contains NAME (case ignored).
- **Machine.** `run`'s options choose it: `--firmware`, `--board`, `--flash`, `--settings`, `--usb-dir`, `--sd`,
  `--c64-roms`, `--speed` and the rest. `--script`, `--control` and `--gdb` are refused. `--max-seconds` is ignored.
  Window and sound as with `run`: without `--headless` a window shows each scenario's machine in turn and closes
  when the run is over; closing it by hand stops the run, and the scenarios left end as ERROR. Host keys reach the
  machine as in `run`'s window; the host's Caps Lock is not pressed into it at the start.
- **A fresh machine per scenario.** The flash file is copied into a scratch directory, so it is read, never written.
  Without `--flash` every scenario starts on an erased flash; give `--c64-roms` so the C64 reaches BASIC. A
  writable `--usb-dir` gets the guest's writes back, as in `run`. `--usb-dir-work` is the scenario's scratch
  directory.
- **Sound.** On with the window, off with `--headless` (as `run`); `--audio on|off` decides either way.
  `--audio-wav FILE` writes a WAV either way; every scenario writes it anew, so the last one's stays.
- **Network.** The runner switches on `--net user` itself, with a forward from a free host port to the firmware's
  port 80. It also sets the firmware's "Web Remote Control Service" to Enabled in the scratch flash, after your
  `.cfg` files: Commodore's C64U 1.2.1 ships it disabled. Another `--net` mode is refused. Your `--hostfwd` forwards
  are kept.
- **Boot.** The machine runs 20 frames at a time until the C64 screen shows `READY.`, at most 3000 frames.
- **Captures.** `I capture "label"` writes `<captures>/<scenario>/<label>.png`. The folder comes from `--captures
  DIR`, else it is `captures/` beside the feature file.
- **Media.** A path is taken as absolute, else beside the feature file when it exists there, else from the current
  directory. A missing medium makes the scenario ERROR: `no such medium: <path>`.
- **Output.** Text as C64RE prints it, or `--json`: `{parseErrors, results, exitCode}`. Each result has its checks
  (pass, the value found, the cycle), the unchecked lines, the model, the input offsets, series and captures.
- **Exit code.** 0 when every scenario passed or stayed unchecked, 1 on a failure, 2 on a parse error or when every
  scenario errored.
- **Verdicts.** PASS; FAIL (a check did not hold); UNCHECKED (no `Then` could be decided); ERROR with the reason (a
  wait that did not happen, a medium the firmware refused, a missing medium). SKIP does not occur: capture is built.

MCP: `emu_scenario` in `ue2-mcp` (`docs/status/mcp.md`) runs the same command and returns its JSON.

Example, the PETSCII Fighter run (`run/pfu/pfu-fight.feature`, not in the repo):

```sh
G=~/Downloads/PETSCII-FIGHTER-ULTIMATE-1.0
ue2emu scenario run/pfu/pfu-fight.feature --board c64u --firmware ~/Downloads/c64u_v1.2.1/update_1.2.1.ue2 \
    --flash run/pfu/flash.bin --settings $G/PFU-1.0.cfg --settings run/pfu/sampler-on.cfg \
    --settings run/pfu/pfu-reu-preload.cfg --usb-dir "$G,ro" --captures run/pfu/out
```

## The notation

A feature has `Feature:` with a title, then `Scenario:` blocks with Given, When, Then and And lines. `#` starts a
comment, also at the end of a line (outside quotes). Whole-line headers: `# model:`, `# targets:`, `# mask:`, `# by:`.
A When or And line is a step when ue2emu knows the step, otherwise a criterion. A `Then` that nothing can decide is
listed as unchecked.

Refused, each with its line: `Background`, `Scenario Outline` and `Examples`, tags, `But`, tables, docstrings, a key
or joystick started but never released, a `wait until` without `within`, and a scenario without Given, When or Then.

**Given**
- `Given a bare machine`
- `Given the medium|disk|cart "path"`: a PRG by REST `runners:run_prg`, a CRT by `runners:run_crt`, a D64, G64, D71,
  G71 or D81 mounted on drive A by `drives/a:mount`. The schedule starts at the next frame boundary; after a PRG the
  machine runs 30 frames more.
- `Given the region "name" covers c,r to c,r`: a rectangle of the text screen, with its colour RAM.

**When (steps)**
- `I wait N frames` / `I wait N cycles`
- `I type "TEXT"`: `{RETURN}`, `{QUOTE}`, `{SPACE}`, `{CLEAR}`. Each key is held 80 000 cycles, then released for
  80 000. The step runs max(4 frames, keys × 160 000 cycles + 2 frames).
- `I hold the key "KEY" for N frames`, `I hold the keys "A+B" for N frames`
- `I start holding the key "KEY"` … `I release the key "KEY"`
- `I hold joystick 1|2 DIRECTIONS for N frames` (up, down, left, right, fire; joined by `+`, `,` or `and`)
- `I start holding joystick 1|2 DIRECTIONS` … `I release joystick 1|2`
- `I wait until PREDICATE within N frames`
- `I insert the disk "path"`, `I swap in disk "path"`, `I turn to the side "path"`: when the new medium is a disk,
  the one in drive A is taken out first (`drives/a:remove`). Then 30 frames, the medium goes in as `Given the medium`
  does, and 30 frames more. A PRG is run.
- `the machine switches to c64-pal|c64-ntsc`
- `I read the series "$addr[:len][@lens]", … every frame|N frames for N frames [at raster line L]`
- `I capture "label"`

Keys are C64RE's names: letters and digits, `SPACE`, `RETURN`, `RUN_STOP`, `L_SHIFT`, `R_SHIFT`, `CTRL`, `C_EQ`,
`HOME`, `DEL`, `F1`/`F3`/`F5`/`F7`, `CRSR_RT`, `CRSR_DN`, `LARROW`, `UP_ARROW`, `POUND`, `RESTORE`. In the Ultimate's
menu they are the C64 matrix keys too.

**Predicates** (for `wait until`)
- `the drive is idle`: drive 8's LED was on and went off.
- `the screen is still for N frames`
- `the CPU reaches $XXXX`: a stop at the address; the whole C64 stands on the instruction.
- `the screen shows "TEXT"`, `"region" shows "TEXT"`, `"region" changes`
- `$XXXX is $YY`

**Then (checks)**
- `$XXXX[@lens] is $YY [$ZZ …]`, `is not $YY`, `is one of $YY, $ZZ`. Lenses: `cpu` (default), `ram`, `io`, `rom`,
  `cart`.
- `$XXXX[@lens] is $YY throughout the next N frames [at raster line L]`: one sample a frame.
- `the CPU is at $XXXX`
- `the screen shows "TEXT"`: upper-cased, spaces collapsed, within one row of the text screen. Refused in a bitmap
  mode.

**The Ultimate's forms (S50 D3)**
- `I press the menu button`: held 100 ms, with `--trx-io` the rocker's up (200 ms).
- `I use the rocker "up|up-long|down|down-long"`: needs `--trx-io`, as the control language's `rocker`; without it
  the step is an error.
- Predicate and check `the menu shows "TEXT"`: the overlay's text while the overlay is on the picture, matched per
  line like the screen. A closed menu shows nothing, though its text stays in the text RAM.
- Predicate and check `the console shows "TEXT"`: the firmware console since power-on (the newest MiB at least,
  as the control language keeps it).
- `# model: c64-pal|c64-ntsc` and `the machine switches to …` set the firmware's System Mode over REST.

C64RE reads the Ultimate's forms as unchecked criteria.

**Not built (S50 D1)**, each a parse error that says it is C64RE's: `Given the snapshot`, `Given the mark`, `I set the
anchor`, `variant … assembles|loads`, `the baseline fails|passes`, `equals the accepted baseline`, `Given the region
"name"` without a rectangle, and `When branch "x" runs for N frames`.

**Input placement (S50 D6)**
- `--input-offset N`: every input step presses N cycles past where it would.
- `--jitter-seed S`: step i presses `mix32(mix32(S) ^ (i+1)·0x27d4eb2f) mod frame` cycles later.
- `--sweep K`: each scenario runs K times with the offsets `i·frame/K`. The first failing offset is reported for
  `--input-offset`.
- Every input step's offset, press cycle and release cycle are in the result. The menu button and the rocker count
  as input steps.

## Differences from C64RE

- **Model switch.** The firmware writes the video format at once. The C64 switches at the next frame boundary after
  that write (the bridge, S25 §2), so within one frame. The runner then waits until the C64 runs the new model.
- **Boot and media.** The firmware boots first; the warm-up to `READY.` may take up to 3000 frames (C64RE: 400).
  The firmware loads and types RUN for a PRG; C64RE types RUN itself.
- **The REST service.** The scratch flash gets "Web Remote Control Service=Enabled" (see Network above).
- **Input timing.** Inputs are applied where the machine stands at or after their cycle: the first instruction
  boundary, a few cycles late at most. The result records the planned cycle, as C64RE does.
- **A file with a bad line runs nothing** (S50 §2). C64RE runs the scenarios of the file that did parse.
- **Regions.** C64RE's feature runs refuse region predicates. ue2emu answers them, as C64RE's capture runs do
  (`run-scenario.ts`).
- **Bitmap refusal.** `the screen shows` is refused when `$D011` bit 5 (bitmap) is set. C64RE tests TRX64's mode
  number with `(mode & 3) == 2`, which is extended-colour text rather than a bitmap mode.
- **Messages.** The message for an unknown predicate also names the Ultimate's predicates.

## Verified (2027-01-01)

| What | How | Result |
|---|---|---|
| The notation (T1) | `cargo test -p ue2emu scenario::tests::t1` against `scripts/scenario-golden.mjs`'s output of C64RE e6849552 | 64 cases equal; the 4 D1 samples refused as C64RE's |
| Cycle timing (T2), checks and verdicts (T3), input placement (T6) | `scenario::tests` against a fake machine | pass |
| A feature on Gideon's 3.16 firmware (T4) | `scripts/smoke-scenario.sh`, part of `scripts/gate.sh` | 3 PASS, 1 unchecked line, 2 captures; `# model:` and the switch each turn the erased flash's NTSC into PAL; a failed check exits 1; a sweep of 2 passes; the rocker without `--trx-io` exits 2; a bad line exits 2 and runs nothing |
| `emu_scenario` (T7) | `scripts/mcp-smoke.py` | PASS, exit code 0 |
| PETSCII Fighter Ultimate (T5) | `run/pfu/pfu-fight.feature`, headless, `--speed max`; and with the window and sound at real time | PASS: 4 checked, 1 unchecked, 17 captures, 119 s wall, the flash file unchanged; the windowed run PASS, watched by Alex (2027-01-01) |
