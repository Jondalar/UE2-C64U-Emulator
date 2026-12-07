# The monitor (S23)

TRX64's monitor runs against UE2's C64. The verbs are TRX64's own, from `trx64-monitor` (their Spec 864); UE2 is
its second host. Design and the division of labour: `docs/specs/S23-monitor.md`.

**M1 works.** `crates/ue2emu/src/monitor/mod.rs` implements `MonitorHost`:

- `machine()` hands over the TRX64 machine. `ue2-core` still knows nothing about TRX64: `C64Backend` grew a
  `as_any_mut` hook, `C64Port` a `backend_mut`, and the bridge a `trx64()` accessor, so the frontend downcasts and
  the core stays ignorant (that is what keeps `--c64 none` honest).
- `cpu(Device::Host("fw"))` is the firmware's RISC-V: 32-bit addresses, `pc` and the 32 ABI-named registers,
  memory through the same `peek8` the GDB stub reads with, DDR writable and its IO not. No flag register, no
  disassembler, no debug gates — the watch tables are a 6502 shape.
- The marked address spans (TRX64 Spec 804) are stripped on the way out, so the control protocol carries what a
  reader wants and the library keeps the marked form.

**Surfaces.** `monitor <cmd>` on the control port (S08), and `emu_monitor` over MCP on top of it.

**Without a C64** (`--c64 none`, e.g. a MultiCore run): only the device views answer (`itu`, `cart`, `joy`, `flash`,
`sd`, `usb`, `net`, `audio`, `trx`, `dir`); every other verb says it needs `--c64 trx64` (S45 §7a).

**M2 is done.** The library sees every line first and returns `None` for what it does not own; our dispatch takes
it from there and appends its own section to `help`. TRX64 gains no notion of this emulator — the dependency stays
one-way.

| Verb | What it answers |
|---|---|
| `fw [tasks]` | The firmware's RISC-V: `pc` with its symbol and the 32 ABI registers, or the FreeRTOS task list. |
| `fw m ADDR [END]` | The firmware's memory and IO, hex, at most 256 bytes; IO read without side effects, as the GDB stub reads it (S41). |
| `clock` | The emulator's clock, the firmware's instructions and idle skips, the C64's cycle. |
| `config …` | The settings, in all the ways the menu has them (below). |
| `itu` | The capability word, the FPGA version, the ms/us timers, and the interrupt controller by source name. |
| `cart` | What the firmware programmed for the C64: mode, stop, cartridge type and variant, the cart ROM window, KERNAL, REU and its size, the sampler, serve-while-stopped, the clock-detect lines, and the command interface. |
| `flash` | The chip and its JEDEC ID (the W25Q128 with its status registers), the image behind it, sectors not written out yet, config pages in use of the chip's count. |
| `sd` | The card: sectors, size, write protect. |
| `usb` | The hub ports and what is on each. |
| `dir [path]` | What is on a medium — `/`, `/flash`, `/Usb0`, `/Temp`, the SD card — read by the firmware itself. |
| `net` | The MAC the firmware programmed, the RX filter, the buffer queues, the TX register. |
| `audio` | Socket 1, the engines built with their model, and the address windows routed to each chip. |

The device verbs read what the firmware reads — through the side-effect-free `peek8` the GDB stub uses, or out of
the device's own state where the register is write-only — and decode it with the firmware's own names
(`itu.h`, `c64.h`). Nothing is interpreted beyond that: when a line looks wrong, the machine is wrong. A machine
without the device says which one is missing rather than inventing zeroes.

**`config` is the whole cycle** (`crates/ue2emu/src/monitor/config.rs`), and it works the way the menu works:

| Line | What happens |
|---|---|
| `config [cat [item]]` | The settings as the flash holds them, decoded through each item's own definition and marked `flash` or `default` (S21). |
| `config flash` | The raw page decode: which pages a store claimed, and how many records each holds. |
| `config set <cat> <item> <value>` | Checked against the item's definition here, then handed to the running firmware as a two-line `.cfg`, which applies and effectuates it. |
| `config write` | The items `set` changed in this session, into the config pages — where the next boot finds them. |
| `config write <path>` | Every item of every store as a `.cfg`, at a path inside the machine: `/temp`, `/flash`, `/Usb0`, the SD card. |
| `config read <path>` | That `.cfg` handed to the firmware, which applies and effectuates it. |

Reading is ours alone; changing is not. The firmware holds its own copy of every store and writes that copy back
over anything we put in a page, so `config set` comes before `config write` and `config write` says so when nothing
was set.

**Why the firmware writes the files.** `crates/ue2emu/src/monitor/uci.rs` pushes a command into the UCI block (S15)
as a host access — not a C64 bus cycle, so the unlock detector and the `$FF00` trigger stay untouched — runs the
firmware until the block has the reply, and reads the reply data and the status string back out. Every `.cfg` the
monitor puts inside the machine goes through the firmware's own DOS target on that transport
(`OPEN_FILE`/`WRITE_DATA`/`CLOSE_FILE`), because FatFs keeps one sector of each mounted volume in a window it will
not read again while it holds it: a directory entry we added behind its back can simply go unseen, and that is
exactly what happened when this was tried with our own FAT writer. Writing through the firmware also means every
medium works with no writer of ours per medium. One rule came out of it: a write command carries less than one
512-byte sector, because FatFs hands a full sector straight to the block device and the USB controller fetches
that data by physical address — which cannot reach the command interface's register RAM.

The block is refused while the C64 has a command in flight, a firmware that never enabled the command interface is
named together with the setting that turns it on, and the firmware's own status string is what the monitor prints,
so a build without `CTRL_CMD_LOAD_CONFIG` (it was added to the firmware fork in `Add UCI control command to load
config file`) says `UNKNOWN COMMAND` instead of pretending.

**M3 works, both CPUs.** A debug monitor for an Ultimate has to stop two things, and they are not symmetric.

`fw halt | go | step [n]` holds the firmware's RISC-V — and with it the whole machine, because the C64 only
advances while the firmware drives it. The answer says so, because a firmware breakpoint is a consistent snapshot
of both and therefore hides exactly the bugs that live between the two clocks (issue #2 was one). The machinery is
the GDB stub's; the monitor is a second door onto it, and the run loop asks before every slice whether the
firmware is held, still serving commands while it is.

`c64 reset` resets the C64 and releases it through `C64_MODE`, as the firmware does (S41: also the release of a new
core that the firmware holds in reset after `core present`).

`c64 [halt | go | step [n]]` stops the C64 and leaves the firmware running. It **is** the stop the machine already
has: `Hold::Cpu` in TRX64 is "DMA / freeze / C64_STOP", one mechanism, which the firmware reaches by writing
`C64_STOP` — so the monitor writes the same register with the same side effects. The last writer therefore wins
(the firmware releasing its DMA stop releases ours), which is why every answer reports the state it *read*, never
the state it wrote. Under that hold the VIC, CIAs, SID and drive 8 keep running, so a halted C64's cycle keeps
advancing; only the 6510 stands.

`status` gives both. On the host trait, `set_halted`, `resume` and `step` are implemented: `resume(Forever)`
answers `Resumed` because this C64 is driven by the firmware — the stop arrives later through `on_stop` — and the
bounded forms run the machine inside the call until the stop holds.

**A bounded run is the machine running** (S23 §3). `until`, `ret`, `n`, `step`/`z`, `c64 step` and VICE's
`ADVANCE_INSTRUCTIONS`/`EXECUTE_UNTIL_RETURN` arm a stop in the bridge (`monstop.rs`: an address or a count) and let
go of `C64_STOP`; then the machine runs as always — firmware and C64 together, through `run_cpu` with the cartridge
observer, the UCI wait, the SID tap, the rings and guest DDR lent — and the bridge holds the 6510 at the boundary of
the stop. The answer comes when it holds; afterwards the C64 stands there, stopped through `C64_STOP`. The
firmware's clock moves with the run. A run that does not get there ends on `c64 halt`, `c64 reset`, a held
firmware, a core change, or after 30 s of the machine's time (`budget`). `c64 reset` gives the firmware's own pulse,
the line held for 100 µs of the machine's time.

Up to 0.7.6 these verbs ran TRX64's core on their own with the firmware's clock standing: the cartridge observer, the
UCI wait and the SID tap never saw them, and until 0.7.6 lent them guest DDR the REU's DMA read its floating bus
(`until` over a loader's fetch filled the C64's zero page with one byte, UltimateNewcomer, 2026-12-06).

**M4 works: the VICE binary monitor.** `--vice-monitor [ADDR]` (default `127.0.0.1:6502`, off unless asked for)
serves the protocol C64 Studio, IceBro Lite, VS64, VS65 and the .NET bridge speak — `crates/ue2emu/src/vice.rs`,
ported from VICE 3.10's `src/monitor/monitor_binary.c`, byte for byte where the layouts are concerned. The C64 core
only: the protocol's memspace byte names machines and every register on the wire is 16 bits, so the RISC-V is not
reachable there at all.

Implemented: `PING`, `VICE_INFO`, `BANKS_AVAILABLE`, `REGISTERS_AVAILABLE`, `REGISTERS_GET`/`SET`, `MEM_GET`/`SET`,
the five `CHECKPOINT_*`, `ADVANCE_INSTRUCTIONS`, `EXECUTE_UNTIL_RETURN`, `KEYBOARD_FEED`, `RESET` and `EXIT`.
Everything else is refused with the error code VICE would use, and `QUIT` detaches instead of ending the emulator —
a debugger does not get to do that. The banks keep the C64's own names (`default`/`cpu`, `ram`, `rom`, `io`,
`cart`), because a client looks them up by name. The event order clients wait for is reproduced: `REGISTER_INFO`
then `STOPPED` on a stop, `RESUMED` on the way out, `CHECKPOINT_INFO` before the stop it caused.

A checkpoint is armed on the machine, not polled by the run loop. Load and store go through the bridge's access
watch and its observer; exec goes through TRX64's own `exec_watch`, because an instruction fetch never reaches
`on_access` — that hook is the load/store path. Both of the bridge's observers carry the gate, the one for plain
runs and the one for cartridge runs, so a checkpoint fires with a cartridge on the bus as well as without one.

Where our framing is better than VICE's, deliberately: VICE drops one byte on a bad magic and desyncs on a short
body; we bound-check every field and resynchronise on the magic.

TRX64's own spelling answers as well, on the C64: `g [addr]`, `x`, `until <addr>`, `z`/`step [n]`, `n`/`next [n]`,
`ret`. `bk` is the library's own and already works against our host; what `trx64-monitor` does not carry is the
*run* verbs — nothing in it calls `MonitorHost::resume` or `::step`, so those are still in TRX64's daemon. Our
dispatch only sees what the library declined, so when they land upstream the library answers first and ours fall
away without a collision.

**Still upstream:** the run verbs above, and an entry point for delivering an asynchronous stop back into the
library (`on_stop` has no caller yet).

### Verified

| Check | Result |
|---|---|
| `cargo test --workspace` | green (13 in `ue2emu::monitor`, 3 in `ue2emu::vice`, 93 in ue2emu) |
| `cargo clippy` on the changed crates | no new warnings |
| Booted 3.15, `monitor r` over the control port | the register panel with the flow line, `.;e5cd 00 00 0a f3 nv-bdiZc  MAIN`, the port and vector lines |
| `monitor m 0400 0407` | `>C:0400  20 20 …`, screen RAM |
| `monitor d e000 e001` | `$e000  85 56     STA $56` |
| `monitor wr` then `m` | the bytes read back |
| `monitor nonsense` | `unknown monitor command 'nonsense'` — our dispatch takes what the library declines |
| `monitor device` on a booted 3.15 | `device: c64   (c64 \| drive8 \| fw — anything but c64 is read-inspect r/m/d)`; `device fw` selects it |
| `monitor fw` | the 32 registers with `pc  00035da8  prvIdleTask+0x2c` |
| `monitor clock` | the emulator's ms and clocks, the firmware's instructions and idle skips, the C64's cycle |
| `monitor config flash` on a `--settings` flash | 11 pages with their names (`GEN.`, `C64.`, `U64C`, …) and record counts |
| `monitor config "C64 and Cartridge Settings" "REU Size"` | `REU Size=16 MB   (flash)`, the value `--settings` wrote; an item nobody stored reads its firmware default |
| `monitor config read /Usb0/change.cfg` on a booted fork build | `  /Usb0/change.cfg  00,OK`, and the firmware console shows `Effectuating settings of store 'C64 and Cartridge Settings' after loading.` |
| `monitor config read` on a file that is not there | the line fails with the firmware's own `88,CANNOT OPEN CONFIG FILE` |
| `monitor config set "C64 and Cartridge Settings" "REU Size" "2 MB"` | `[C64 and Cartridge Settings] REU Size=2 MB`, the firmware effectuates the store, and a bad value is refused here with the item's own choices |
| `monitor config write` after it | the item in the config pages; `monitor config … "REU Size"` then reads `2 MB   (flash)` |
| `monitor config write /temp/all.cfg` and `/Usb0/settings.cfg` | 179 items in ~4.9 KB, written by the firmware; the stick's copy reaches the host directory through the `--usb-dir` sync |
| `monitor config read` on that dump | `00,OK` with an empty parse log: the firmware accepts its own spelling back |
| `monitor g` / `z` / `step 3` / `n` / `ret` / `until` on a booted 3.15 | each answers on the C64 with its state and the instruction count; `g c000` sets the PC first; `until f000` runs out its budget and says so |
| `monitor bk` | `no breakpoints (set: bk <addr>)` — the library's own verb, against our host |
| `until_over_an_reu_transfer_moves_the_reus_bytes` | `until` over a fetch with the `$FF00` trigger and a stash: `de ad be ef` from the REU at `$0400`, the stash in DDR at REU `$000100`; without the lease `$0400` read `ff ff ff ff` |
| `register_edits_hold_over_a_step` | `r a=12 x=34 y=56 sp=f0` then `step` over a `NOP`: all four hold. With TRX64 v0.14.7 only `r pc=` reached the core the run executes (`c64_core`); v0.14.8 writes both |
| `scripts/smoke-c64-carts.ctl` after the observer change | 27/27, unchanged |
| The port audit (S23 §9.1) | every verb in `help` answers, except the 45 the library lists from the daemon's own help text and does not dispatch; those are pinned so drift fails the test either way |
| A checkpoint on a booted 3.15 | set exec `$f000-$ffff`, resume, and the events arrive as `CHECKPOINT_INFO`, `REGISTER_INFO`, `STOPPED` with the C64 stopped at `$f116` |
| `scripts/vice-client.py` against a booted 3.15 | 16/16: ping, the version, the six banks by name, the eight registers with VICE's own ids, `PC=$f116`, memory through the `rom` bank, a checkpoint set and listed, `ADVANCE_INSTRUCTIONS` answering with `REGISTER_INFO` + `STOPPED` as events, `OBJECT_MISSING` for a checkpoint that is not there, `CMD_INVALID_TYPE` for a command we do not have, and `RESUMED` after `EXIT` |
| `scripts/smoke-monitor.ctl` and the `vice` case in `smoke-all.sh` | 9/9 (S23 §9.5, §9.6); the script also greps the log for `REU Size=2 MB   (flash)` |
| `monitor itu` on a booted 3.15 | `capabilities 0x34800222` (with `--usb-dir`, so `USB_HOST2` is in it), `low enabled 0x95 timer usb cmdif reset`, `high enabled 0x6a 1581 wifi hdmi unlock` |
| `monitor cart` | `cartridge type 0x00 variant 0 none, not active`, `cart rom 0x03c00000, 4 MiB`, `reu on, 16 MB` from the `--settings` flash, `command intf on at 0xdf18, bus id 11` |
| `monitor flash` / `sd` / `usb` | the image path and 11 config pages; a 64 MiB card; `port 1 storage in use` for the `--usb-dir` stick, the other ports empty |
| `monitor c64 halt` on a booted 3.15 | `c64  stopped at $f04a` — read back out of `C64_STOP`, and the cycle keeps advancing because only the 6510 is held |
| `monitor c64 step 4` (up to 0.7.6, out of band) | `4 instruction(s), 16 cycles`, PC $f04a → $f079, the firmware's clock untouched |
| `monitor c64 halt`, `c64 step 4`, `n`, `step 3`, `until e5cd`, `ret`, `c64 reset` on a booted 3.15, as free runs | `4 instruction(s), 12 cycles` from $fd7e to $fd84 with the firmware's clock moving; `n` and `step 3` in the KERNAL's RAM test; `until e5cd` stops in BASIC's keyboard wait after 2.1 M cycles, `pc`; `ret` there waits for a key that never comes and ends as `budget` after the machine's 30 s; the reset leaves the C64 at $fce2 and the firmware's reset handler runs, as for its own reset |
| `the_trx64_spelled_run_verbs_answer_on_the_c64` | over `JSR $c010` / `NOP` / `RTS`: `z` into the subroutine, `ret` to $c003, `n` over a `NOP` and over the `JSR` as one, `step 3`, `until` where it stands answers `pc` at once, `c64 step 2`; each stopped where it says |
| `a_run_that_does_not_get_there_still_answers` | `until` into a `JMP *` loop: `c64 halt` ends it (`halted`), `fw halt` ends it (`the firmware is held`) and refuses the next run, and the machine's 30 s end it (`budget`); a second run while one is on its way is refused |
| `a_reset_is_a_pulse_in_the_machines_time` | the machine runs ≥ 100 µs with the line held, the 6510 takes its vector, a run on its way ends with `reset`; refused while the firmware is held |
| `advance_answers_at_once_and_stops_when_the_machine_got_there` | the VICE port over a socket: the `ADVANCE_INSTRUCTIONS` reply first, then `REGISTER_INFO` and `STOPPED` at $c002 after two `NOP`s |
| Free runs, workspace and smokes | 739 tests, `smoke-c64-all.sh` 17/17, `smoke-all.sh` with `monitor` and `vice` (the client now takes `RESUMED` between the reply and the stop), `smoke-core-swap.sh` |
| `monitor fw halt` / `status` | `fw   held at 00035db8  prvIdleTask+0x3c  (the monitor asked)` plus the line that the C64 stands with it; `fw step 3` retires three, `fw go` brings both back |
| `monitor dir` on a booted 3.15 | `/` lists the four mounts (`SD`, `Flash`, `Temp`, `USB0`), `/flash` its `config` directory, `/Usb0` the files on the stick |
| `monitor net` / `audio` | no MAC programmed and RX off on a machine without `--net`; socket 1 empty, engines 1 and 5 as 6581, one window line `$d400-$d7ff -> chip 0` (48 mirrors collapsed) |
| TRX64 repin 0.7.3 → 0.8.2 | no code change needed; `smoke-all.sh` 7/7, `smoke-c64-carts.ctl` 27/27 with the freeze and both SID loads, UltimateDemo2026 detection all `[ OK ]` |

### Open

- `r`/`m`/`d` still read the C64 after `device fw`: the library (v0.14.5) selects the device but does not route those
  verbs through `CpuView`; `fw` shows the RISC-V's registers.
- The verbs of the second half of the extraction (`g`, `until`, `step`, `bk` hits) answer through our fall-through
  until they land upstream.
- VICE checkpoints do not hold the 6510 at the hit: the bridge ends the run there, and `C64_STOP` follows only from
  the port's poll after the slice. Until then a load/store hit lets the C64 run on past it, and an exec hit stops
  every run again at its PC with the chips standing instead of running under `Hold::Cpu`. Nothing steps off an exec
  checkpoint either: TRX64 checks `exec_watch` before the first instruction too, so a resume at its PC hits it again.
  The bounded runs' stop (`monstop.rs`) holds at the boundary; checkpoints do not use it yet.
