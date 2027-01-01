# Features

One line per feature, as of 0.9.0 (TRX64 v0.14.14). Details: `docs/status/`, specs: `docs/specs/`. What is missing:
`docs/status/gaps.md`.

## Firmware and board

- Runs the unmodified firmware application: `ultimate.elf` or the application inside a `.ue2` update.
- Ultimate 64 Elite II, C64 Ultimate and C64C Ultimate (`--board u64ii|c64u|c64cu`); Commodore C64U firmware 1.1.0
  and 1.2.1 boot and install. `c64u` is the measured C64U: XC7A50T, the W25Q128 flash, BLACKBOARD 0; `c64cu` the same
  board with the XC7A100T (S47).
- The FPGA core number from the firmware's bitstream (1.1.0: 125, 1.2.1: 126), or `--fpga-core` (S47 §9).
- SPI flash chip S25FL128L or W25Q128JV (`--flash-chip`), the W25Q with its status registers and block protection; a
  100T with either chip (S47).
- `ue2emu install`: runs a `.ue2` updater into a flash image, as on the device, on the machine `--board`, `--caps` and
  `--flash-chip` give.
- `ue2emu settings` / `run --settings`: print and preset every firmware setting as a `.cfg`.
- `--config FILE.toml`: all run options in one file.
- RV32 CPU with idle skip; `--speed realtime|max`.
- SPI flash image persists the configuration (`--flash`).
- Menu overlay with the menu button and cursor keys; window or `--headless`.
- LEDs (S48): case LEDs 1-3 with the menu's 16 sources, the C64U keyboard lighting and lamp, the LED strip; a second
  window with `--leds`, or `leds` (text, JSON), `leds-png` and MCP `emu_leds`.
- UART console, logged (`--log`).
- WiFi module as a stub: identified, voltages and power settings, radio off and on, "Link Down". Network is Ethernet.

## Storage

- SD card image: browse, read, write (`--sd`).
- USB sticks from images (`--usb`), several on the hub.
- Host directory as a USB stick with safe write-back (`--usb-dir`, read-only option).
- USB devices plugged and unplugged at runtime (`usb-plug`, `usb-unplug`, `--usb-hub`).

## Input

- USB HID keyboard (`--usb-keyboard`), host keys mapped to the C64 matrix.
- Caps Lock is SHIFT LOCK: on the C64U through its keyboard board, which lights the lamp; on the U64 the left SHIFT
  latch (S48, control `shiftlock`).
- USB HID mouse (`--usb-mouse`): 1351 on port 1, window capture, PageDown releases.
- Joysticks on both control ports (`joy`, `joy-hold`, `joy-release`); port select as the firmware sets it.
- Key chords and held keys (`key cbm+z`, `hold`, `release`, `--hold-key`).

## Network

- Ethernet via libslirp NAT with port forwards (`--net user`, `--hostfwd`), or vmnet bridged.
- REST API, web UI (`--web-port`), Telnet, FTP.
- UDP video and audio streams, PAL and NTSC.

## C64 (TRX64)

- C64 boots to `READY.`, PAL, NTSC, PAL-60 and NTSC-50 as System Mode asks.
- C64 ROMs written into the flash image (`--c64-roms`).
- PRG start from the file browser (DMA load).
- Freeze and the Freeze UI.
- U64 turbo up to 64 MHz, timed as measured on a C64 Ultimate, with the VIC's accesses costing 47x and 63x their cycles.
- Smooth picture: every VIC frame shown, one-step scaling.
- Ultimate Command Interface (UCI).
- TRX64-Ultimate pixel layer (`--trx-io`, auto for TRX firmware): RGB565 layer with flip, key and alpha; the freeze
  menu with the machine pause, the freeze session and its commit list, the still and the text layer (S37).
- TRX64-Ultimate's engine (`--trx-io`): the board's frame ring and Timewarp for the firmware, REST rewind and scrub
  (S40, M1).
- TRX64-Ultimate's debug block (`--trx-io`): trxmon, the board's monitor app, runs with breakpoints, watch units,
  steps, the CPU write path, the lens unit, the debugger's session and the instruction trace (S39, S40 phase E; stops at
  instruction boundaries).
- Core dev mode (`--trx-io`): FPGA blocks absent as the TRX bitstream's build switches leave them (`--absent`), their
  windows `noack` (halt with a report) or `ack0`, and the whole core swapped out and back while the firmware runs
  (`core absent` / `core present`) (S41).
- The C64U rocker with `--trx-io`: the ESP32's event packets on the WiFi UART hold the menu and freeze buttons or the
  C64 reset for 200 ms, as the TRX bitstream decodes them; F12 and `button` are the rocker's up (`rocker`) (S42).
- The rest of the TRX bitstream the app sees (`--trx-io`): the reSID8 filter control (CAPS3, the menus, the bypass on
  the reSIDs), drive A as a 1541 only, and the expansion port's slot block, so trex_crt inspects, dumps, writes and
  verifies a `--cart-slot` cartridge on the TRX core (S43).
- MultiCore cores (`--core`, `--icap`, `--handover`): the MultiCore core application runs as any core of
  TRX64U-MultiCore. A profile gives the core's ID word, CAPS and register file in the TRX block. The host's ICAP loader
  answers 0x7A for the multicore board profile, and the hand-over page is written as the host app writes it
  (S44 phase A). With `--icap`, `--cor-dir` and `--core-dir` the host app starts a .cor through the ICAP loader
  (a partial, or a large core by IPROG and the boot magic) and coreapp's way back reboots the host (S44 phase B). The control language holds RESTORE with `restore`, the cores' menu hotkey.
- The MultiCore host's video in those runs: the nine HDMI modes (576p, 480p, 720p, 1080p, 800x600, 1024x768,
  1280x1024) with the picture the mode's size, the mode request at 0x10144F00, the hand-over's video as the starting
  mode, the pixel layer at its PX_OSIZE output size (nearest or bilinear, 16 or 32 bits a pixel), and the box, the text
  layer and the C64 placed per mode. `--screen MODE` puts a monitor that offers only that mode on the HDMI port, or
  none; `--edid FILE` one with a given EDID. A core profile's `c64_type` tries the VIC path of the mode request, and
  its `mode_req` gives a large core its own copy of the mode request and HDMI table (c128, diag, amiga, c64scpu; S45).
- The MultiCore host's random generator at 0x10060920 in those runs, with words from the OS's entropy, for the
  registry's TLS, and a stub of its ESP32 boot control at 0x10060910 (S49).
- MultiCore update packages (`.txu`, S46): `run --firmware X.txu` runs the host app inside, `install --update X.txu`
  checks and writes the parts as the host app does.
- REU on the firmware's DDR, preload and "Save REU", registers at `$DF00-$DF1F` only as on the U64; GeoRAM.

## Cartridges

- Internal cartridge: 28 CRT types of the U64 cart logic.
- Freezers: Action Replay, KCS, Super Snapshot 5, Final Cartridge.
- EasyFlash flash writes, GMOD2 EEPROM, MegaByter, TwoMegabyter, Pagefox.
- Cartridge RAM takes writes while banked out (AR/RR, SS5, Pagefox).
- SID and MUS player cartridges.
- Physical expansion port cartridge next to the internal one (`--cart-slot`), with save and flash decode; EasyFlash 3
  (CRT type 90) with the reset it pulls; TwoMegabyter (CRT type 89).

## Drives

- Drive A and B as 1541 or 1581, D64/D81 mounted from the menu, write-back.
- 1581 floppy controller modelled; the firmware serves the D81.
- Software IEC: the firmware's IEC processor microcode on the C64 bus.

## Sound

- UltiSID 1 and 2 (split instances A-D) on reSID.
- ARMSID in socket 1 (`--sid-socket1 armsid`).
- Ultimate Audio sampler.
- Stereo mixer as set in the menu; audio device (`--audio`) and WAV (`--audio-wav`).

## Debugging and automation

- GDB on the firmware's RISC-V with symbols and FreeRTOS tasks (`--gdb`).
- VICE binary monitor port for the C64 (`--vice-monitor`).
- C64 time travel with TRX64's rings: `rstep`, `whowrote`, `chis`, marks, `goto`, `ringdump`; on by default (`--ring=off`).
  `goto` also puts back the cartridge (banking, RAM, flash, EEPROM), the REU's and GeoRAM's memory and an idle UCI.
  `ringload` takes the TRX64-Ultimate board's `.c64rering` files; `ringdump PATH board` writes their anchors back in
  the board's format.
- Monitor verbs: firmware, C64, cart, ITU, USB, net, SD, flash, audio, joy, trx; step, next, until, return.
- Control port and scripts (`--control`, `--script`): keys, type, wait, expect, screenshots, USB, joy.
- Scenarios (S50): `ue2emu scenario` runs C64RE's Gherkin `.feature` files plus the Ultimate's steps (menu button,
  rocker, menu and console text), each scenario on a fresh machine, timed in C64 cycles, with PASS / FAIL / UNCHECKED
  / ERROR, JSON, input offsets and sweeps; media and System Mode through the firmware's REST API; a window with sound
  that follows the scenarios, or `--headless`; MCP `emu_scenario`.
- MCP server (`ue2-mcp`): Claude Code sessions start, drive and screenshot emulator instances.
- Release gate `scripts/gate.sh`: workspace tests, firmware and C64 smokes, upstream E2E smoke profile.

## Platforms

- macOS (Homebrew tap `jondalar/ue2emu`), Linux, Windows 11 x86-64 (zip on the release).
