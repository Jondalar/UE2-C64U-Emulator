# S48 — LEDs: case LEDs, the C64U keyboard board, keyboard lighting and the LED strip

**Status:** BUILT (2026-12-10), decisions in §7: the models, `Machine::leds`, `HostInput::ShiftLock`, `--trx-io` (§3.9),
the `--leds` window, Caps Lock, control `leds`/`leds-png`/`shiftlock`, MCP `emu_leds`. T1-T7 pass (§6). Open points in §8.
**Repo:** UE2 (u64-emulator). References:
- Firmware (`~/Development/1541ultimate`, `software/`): `u64/bling_board.cc`, `u64/led_strip.cc`, `u64/u64_config.cc`
  (`ledselects[]`, `setLedSelector`, `get_model`), `io/c64/keyboard_c64.cc`, `system/u64.h`, `system/itu.h`.
  The upstream submodule (b617777c) has no `bling_board.cc`; Commodore's `c64u_v1.1.0.ue2` has it (its strings: "Bling
  Board", "Bling Controller", "Keyboard Lighting", "Power LED (if installed)").
- Gateware: `fpga/cart_slot/vhdl_source/all_carts_v5.vhd` (`CART_LEDn`), `fpga/io/itu/vhdl_source/itu.vhd` (`busy_led`),
  `fpga/sid6581/vhdl_source/adsr_multi.vhd` (`env_out`). Gideon's U64 top level is not public.
- TRX64-Ultimate `designs/c64_basic/`: `case_leds.v`, `bling_keyboard.v`, `bling_io.v`, `top.v` (the case LED sources);
  `led_engine.v` at tag `park/led-effects`. These are reimplementations from measurements, not Gideon's source.
- TRX64U-MultiCore `docs/specs/done/T159-led-load-indicator.md` (boundary-scan measurements on stock 1.1.0).
- TRX64 v0.14.8 `Machine::sid_envelope` (TRX64 Spec 855 D6).

**Origin:** issue #49 (schorsch3000): he tests firmware changes in ue2emu before flashing and wants caps lock on any of the
three case LEDs. Alex, 2026-12-10: build all of it ("wenn dann alles"). Schorsch's answer the same day: LED 3 shows
whether a cartridge is active; caps lock as an extra choice for LED 1 and 2 is enough for him.

---

## §1 What the hardware has

| Light | Driven by | Register | Source of the fact |
|---|---|---|---|
| Case LED 1, 2 (H19, H17) | gateware, 16 sources | `U64_CASELED_SELECT` 0x1010040E: low nibble LED 1 ("LED Select Top"), high nibble LED 2 ("Bot") | u64.h:79, u64_config.cc:291,382-383,1440-1448; pins active high (boundary scan, TRX64 top.v) |
| Case LED 3 (G17) | gateware: `CART_LEDn <= not cart_en` | none; follows the cartridge logic | all_carts_v5.vhd:667; Schorsch (#49); G17 high with no cartridge in Gideon's design (T159 boundary scan, `sample_no_cart.json`). The wiring to G17 is not in public source. |
| Keyboard lighting, 71 WS2812 (R16); LED 71 is the lamp next to POWER and shows SHIFT LOCK | LED engine | 0x10100900-0x101009FF | bling_board.cc; T159 (measured on 1.1.0: only R16, M15, R14 toggle) |
| Case LED strip, WS2812 or APA102 (M15 data, R14 clock) | LED engine, pins only while `U64_LEDSTRIP_EN` = 1 | 0x10100600-0x101006FF, `U64_LEDSTRIP_EN` 0x1010040C | led_strip.cc, u64.h:77 |
| Keyboard board input, UART 250 kbaud on J16 | gateware: matrix and RX FIFO | `BLING_RX_DATA/GET/FLAGS/IRQEN` 0x10100800-803, ITU high IRQ 4 | u64.h:35-43, bling_board.cc:171-181,558-574, keyboard_c64.cc:255,364,376,488,499, bling_keyboard.v |

**Case LED sources** (`ledselects[]`): 0 On, 1 Off, 2 drive A power, 3 A|B power, 4 drive A activity, 5 A|B activity,
6 A power ^ A activity, 7 USB activity, 8 any activity, 9 !A act, 10 !(A|B act), 11 !USB, 12 !any, 13 IRQ line, 14 !IRQ,
15 drive B activity. USB activity is `ITU_USB_BUSY` (ITU 0x24); "any" is itu.vhd's `busy_led` = USB | SD | printer busy
(ITU 0x24, 0x25, 0x29). USB and "any" activity are stretched to 50 ms (case_leds.v). Drive activity is the drive's LED,
drive power whether the drive is on. The IRQ line is the C64 CPU's IRQ input.

**Keyboard board codes** (bling_keyboard.v): 0x00-0x3F key down, 0x80-0xBF key up, code = column * 8 + row of the C64
matrix with columns 0/7 and rows 3/7 swapped; 0x55 all keys up; 0x40/0xC0 RESTORE down/up; 0x41 SHIFT LOCK pressed (the
key does not latch; every press sends 0x41 then 0x55, the gateware toggles the lock). While locked, left SHIFT (column
1, row 7) is held in the matrix unless `lock_off` (FLAGS bit 0, written 1 by the menu's key scan, 0 after).
`BLING_RX_FLAGS`: b7 data available, b2 board installed, b1 SHIFT LOCK locked, b0 `lock_off`.

**LED engine** (led_engine.v at `park/led-effects`): 0x00-0xFB colour bytes in the order they go out (the app writes G, R,
B), or the map while MAP b0 is set; 0xFC MAP (b0 map writes, b1 the shift-lock LED takes bytes 0xF9-0xFB, b7/b6
APA102/WS2812); 0xFD FROM, the ring start (`map[k] + FROM`, wrapped at RING); 0xFE INTENSITY, byte * INTENSITY / 128,
max 255; 0xFF a write sends the frame, a read gives b0 busy. Keyboard: 84 LEDs sent, RING 213, shift-lock LED 70. Case
strip: 84 LEDs sent, RING 252, APA102 possible; the app uses "Strip Length" 1-40 of them.

**SID music modes** read `C64_VOICE_ADSR(sidsel * 4 + voice)` (0x10180080 + x, u64.h:154), the envelope of UltiSID
voice x (adsr_multi.vhd `env_out`). Today ue2emu reads 0 there (gaps.md, Audio).

## §2 What ue2emu had before S48

- `U64_CASELED_SELECT` and `U64_LEDSTRIP_EN` are latched and read back (`devices/u64io.rs`); nothing uses them.
- 0x600 and 0x900 are ignored tables; `BLING_RX_FLAGS` reads 0x04 on `--board c64u`, 0 otherwise (`devices/board.rs`).
  Its doc says data/get/irqen stay unmodelled because "3.15 never reads them"; the 1.1.0 app does.
- ITU 0x24/0x25/0x29 writes are dropped (`devices/itu.rs`).
- The drive LED is in `DriveStatus` (`c64-bridge/src/drive.rs`); `cart_en` is in `c64-bridge/src/cart.rs`.
- `C64_VOICE_ADSR` is read-as-zero over 0x80-0x87 only (`devices/c64.rs`); its comment says "no SID runs", which is
  stale with `--c64 trx64`.
- Host keys go straight into the C64 matrix (`ue2emu/src/keymap.rs`); no SHIFT LOCK.

## §3 What gets built

1. **Case LEDs 1 and 2:** the 16 sources from the selector, with the 50 ms stretch. Before the app writes the selector,
   both are off.
2. **Case LED 3:** lit while `cart_en`.
3. **Busy flags:** ITU 0x24, 0x25, 0x29 latched as the sources of 7, 8, 11, 12.
4. **Keyboard board** (`--board c64u` only): host keys go out as board codes into a model of the gateware, which drives
   the C64 matrix and fills the 16-byte RX FIFO; FLAGS, GET, IRQEN and ITU high IRQ 4 as in §1; SHIFT LOCK toggles and
   holds left SHIFT unless `lock_off`.
5. **LED engine**, two instances (keyboard 0x900, case strip 0x600) as in §1; the frame shown is the one sent by the last
   write to 0xFF.
6. **Voice envelopes:** `C64_VOICE_ADSR` 0x80-0x9F answers each UltiSID voice's envelope counter from UE2's own reSID
   engine of each UltiSID receiver (Alex 2026-12-10), clocked up to the C64's current cycle, with or without audio
   output; 0 for voice 3 of a select and with `--c64 none`. Not TRX64's `Machine::sid_envelope`: that is its fastsid
   model, and v0.14.8 never clocks it past chip 0.
7. **Display, headless, MCP:** see §7.
8. **Docs:** README, FEATURES, gaps.md (the ADSR line), ARCHITECTURE, the stale comments in board.rs and c64.rs.
9. **`--trx-io`** (TRX64-Ultimate's bitstream, `designs/c64_basic`, checked against its top.v, bling_io.v, case_leds.v
   and bling_keyboard.v): the keyboard board RX, FLAGS, GET and IRQEN as above, on any `--board`: FLAGS b2 reads 1
   whatever is on J16 (bling_io.v:72), and a TRX64-Ultimate board is a C64U (Alex, 2026-12-10). No LED engines: 0x600
   and 0x900 read 0 and drop writes, there is no strip, and the keyboard is dark except the lamp, amber (bling_io.v
   `AMBER`) while SHIFT LOCK is locked, whatever `lock_off` says. Case LEDs: until the selector is written LED 1 shows the C64 out of reset
   and LED 2 is on (`gt_ready` and video locked); the sources see drive A always powered, no drive B, no IRQ line, and
   "any" includes drive A activity. LED 3 is always off (`LED_CASE3n` is tied off).

## §4 Not built

- LED 3 as a free output: no register in the stock gateware drives it (§1). Needs gateware of one's own; ue2emu runs
  Gideon's register map only.
- "Programmatic" LED mode (Alex, 2026-12-10: later, after a measurement). Upstream 3.15 (led_strip.cc, `6406b877`,
  "untested") and the C64U's 1.2.1 (changelog-1.2.1.txt: "hands control of the keyboard and case lighting to programs
  running on the C64"; rebuilt from its disassembly in jusii/prkl_ultimate `679d1b38f`, bling_board.cc and
  led_strip_c64u.cc) set `C64_VIC_SPLIT` = 1 and a direct map, after which C64 writes to $D200-$D2FF reach the LED
  data. ue2emu only latches `C64_VIC_SPLIT`. One 256-byte window and two engines on the C64U: how the gateware
  splits it, and what $D200-$D2FF reads then, is in no source. To be measured on a C64U with 1.2.1 first.

## §5 Measure first

Before the models are written, run the 1.1.0 app (`--board c64u`) and log its accesses to 0x600-0x6FF, 0x800-0x803,
0x900-0x9FF, 0x1010040C/0E and 0x10180080-9F. Whatever differs from `bling_board.cc` as read here goes into §1 first.

**Measured 2026-12-10** (`run --firmware c64u_v1.1.0.ue2 --board c64u --log io`, 25 s emulated, `--c64 trx64`): it matches
the source. FLAGS is read at start (0x04), IRQEN = 1 at 7.92 s, after the boot pattern; no GET/DATA access without a key.
0x900: the colour bytes, MAP 0x00/0x01/0x02, FROM stepping by 3 (the ring), INTENSITY, 0xFF written after each frame,
0xF9-0xFB = 0 after the boot pattern's own 0x41 (lock off); never read. `U64_CASELED_SELECT` = 0x40 (LED 1 On, LED 2
Drive A Act, the menu's defaults). `U64_LEDSTRIP_EN` = 1 all the time and 0x600 written all the time (INTENSITY 0x64,
FROM, 0xFF); its MAP takes only 0x00/0x01, so no protocol bit. `C64_VOICE_ADSR` 0x80-0x82 polled (UltiSID 1-A).

## §6 Tests

- T1 unit: each of the 16 case LED sources, the stretch, LED 3 with `cart_en`.
- T2 unit: RX FIFO, GET, FLAGS, IRQ 4, SHIFT LOCK toggle and `lock_off`, the code table against bling_keyboard.v.
- T3 unit: the LED engine's map, ring, intensity and shift-lock override against led_engine.v.
- T4 unit: `C64_VOICE_ADSR` follows a gated voice on UltiSID 1 and 2.
- T5 run, 1.1.0 app, `--board c64u`: after boot the keyboard frame is not dark; SHIFT LOCK lights LED 71 C0/A0/00 (before
  intensity) and the C64 sees SHIFT; opening the menu sets `lock_off`.
- T6 run, upstream app: "LED Select Top" = Drive A Act lights LED 1 while the drive loads; a CRT lights LED 3.
- T7: Alex checks the window. Passed 2026-12-10 (1.1.0, `--board c64u --leds`, Steel Ranger 2 from a USB stick).

**Run 2026-12-10** (headless, control script, `leds` and `leds-png`):
- T5: after boot `keyboard 70/70 lit in 1 colour, most 2F2A21 (70)`, the lamp dark. After `shiftlock`: `lamp 241E00;
  SHIFT LOCK locked`, $028D = 01, and `a` types a shifted A; a second `shiftlock` gives `lamp dark`, $028D = 00. The menu's
  key scan writes FLAGS 0x01 and, 15 µs later, 0x00, every 20 ms (131 times in 2.6 s), so `lock_off` is a pulse: the
  snapshot showed 0 each time. That is the firmware (keyboard_c64.cc), not a fault.
- T6: `LED Select Top=Drive A Act` (select 0x44): `case 1 on, 2 on, 3 off` from about 2 s after `load"big",8` until the
  load ends, off before; after Run Cart on c01-normal-8k.crt `case 1 off, 2 off, 3 on`.

## §7 Decisions

- **D1 (Alex, 2026-12-10: "b ist am besten"):** a window of its own, apart from the C64 picture: the C64U keyboard
  drawn with its 70 LEDs at their places under translucent keys (as on the Starlight, Founders and C77 boards), the lamp (LED 71) next to POWER, case LEDs 1-3 and the case
  strip. Mock: https://claude.ai/artifact/HWMJxyBDWExUd4Q6nNVAbD (b). The LED places in the mock are estimated from
  `MapLeftToRight` (17 columns, 5 bands); the real places are to be measured or taken from a photo of the board.

- **D2 (Alex, 2026-12-10):** the Mac's Caps Lock is SHIFT LOCK. macOS reports each press of it as one event; each sends
  0x41 then 0x55 to the keyboard board model, so the Mac's caps light and the C64U lamp go together. The Mac's state is
  read at start, so both begin the same. Without a keyboard board (`--board u64ii`) the key latches left SHIFT in the
  matrix, as the C64's mechanical SHIFT LOCK does.
- **D3 (Alex, 2026-12-10):** text, JSON and a picture. The control command `leds` prints one line (LED 1-3, the lamp,
  SHIFT LOCK, the colours); the MCP tool `leds` gives JSON with all 71 keyboard LEDs and the strip; `leds-png FILE`
  writes the LED window as a PNG, headless too.
- **D4 (Alex, 2026-12-10):** `--board u64ii` gets the LED window without the keyboard: LED 1-3 and the strip. `--board
  c64u` gets all of it, as in mock b.
- **D5 (Alex, 2026-12-10):** the window opens only with `--leds` (TOML `leds = true`); without it ue2emu starts as before.
  `leds`, `leds-png` and the MCP tool work without it, headless too.

As built: the MCP tool is `emu_leds` (the server's `emu_*` names). On Windows and Linux the host reports no Caps Lock
release, so a press toggles and sends one SHIFT LOCK press; Windows reads the start state from `GetKeyState`, Linux starts
unlocked. With `--usb-keyboard` Caps Lock stays a USB key (HID 0x39), no SHIFT LOCK. The window and the PNG show each LED
byte as the light it gives (sRGB-encoded); the line and the JSON keep the bytes.

## §8 Open points

- The keyboard LED places are estimated from `MapLeftToRight` (`ESTIMATED_LED_GRID` in `ue2emu/src/leds.rs`), not
  measured.
- The IRQ source (13, 14) is the last sampled level of the 6510's IRQ input while the CPU is held.
- RESTORE counts as a held key for the 0x55 all-keys-up rule.
- Drive activity is the drive LED as of the last register access or 1 ms tick, so up to 1 ms old.
- `--trx-io` with `--board u64ii`: the keyboard board counts as fitted (§3.9), so `leds` and `emu_leds` give the
  keyboard (the lamp), but the window, sized by `--board`, draws no keyboard.
- The firmware's LED task reads `C64_VOICE_ADSR` in every pass of its loop, whatever the mode (led_strip.cc:333-335),
  and each read clocks the reSID engines to the current cycle. Without an audio sink (headless) reSID therefore runs
  at full rate: 27 % of the emulation thread at `--speed max` (1.1.0, `--board c64u`, measured 2026-12-10). With a
  window and audio nothing changes; reSID ran at full rate there before.
- reSID starts each envelope counter at 0xAA (envelope.cc:176), so right after a C64 reset the counters read 0xAA
  until they decay. What reDIP-SID's counters hold after a reset is not known.
- `--trx-io`: its default LED 1 is dimmed to 1/8 duty in hardware; ue2emu shows it on. Drive A's share of "any" is
  stretched 50 ms in hardware, not in ue2emu. The selector latch survives a firmware IPROG in ue2emu; ultimate_sys clears it on reset.
