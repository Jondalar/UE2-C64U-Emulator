# S49 — The MultiCore host's random generator, and the TRX page around the WiFi UART

**Status:** BUILT (2026-12-18), released in 0.8.1. The register model, the page decode and a stub of the ESP32 boot
control; T1-T5 pass (§5).
**Repo:** UE2 (u64-emulator). Hardware reference, TRX64U-MultiCore (rel035-int, a61e580b5):
- `host/trng.v`: the registers (`trng_core`'s read case).
- `host/esp_ctl.v`: the ESP32 boot control's registers; `host/top.v` feeds it uart_dma's `boot` and `enable`
  (flowctrl b4 and b5, 1541ultimate `uart_dma.vhd:318-319`, reset 1 and 0 at :414-415).
- `host/app/lib/espflash_board.cc`: `arm` reads the ID at 0x10060912 and sets ARM only when it is 0xE5.
- `host/ultimate_sys.vhd`: the decode. `r_wifi` is `a(23 downto 4) = X"06090"` (0x10060900-0x1006090F); `r_esp` is
  `X"06091"` (the ESP32 boot control, `esp_ctl.v`); `r_trng` is `X"06092"` (0x10060920-0x1006092F). Every address
  with no region is `r_none`: `ack_r` acknowledges it, `fixed_data` is 0.
- `host/app/lib/trng_board.cc`: the app's reads. `trng_ok` wants ID 0x52 and FAIL clear. `raw_word` polls +2 for
  READY and reads +4, +5, +6, then +7.

Gideon's side: 1541ultimate `fpga/fpga_top/ultimate_fpga/vhdl_source/ultimate_logic_32.vhd`. `i_split3` (address bits
11:8) gives the WiFi UART all of 0x0609xx (port 9). `uart_dma.vhd` decodes only `address(3 downto 0)`. TRX64-Ultimate
`designs/c64_basic/ultimate_sys.vhd` has `r_wifi` at `X"06090"` and nothing else in the page.

**Origin:** TRX64U-MultiCore session, 2026-12-18. The host's F5 Download screen shows "Random generator failed its
health test" in ue2emu, so the registry's TLS cannot be tested there.

---

## §1 The problem

- **P1 The read goes to the wrong block.** `wifi.rs` mapped the 256-byte page to the UART, and the UART's 16 bytes
  repeated through all of it. The read of 0x10060920 got the UART's divisor low byte, not 0x52. On the TRX bitstreams
  the UART has only 0x10060900-0x1006090F. A write at 0x10060910 (espflash_board.cc's ARM) changed the UART's divisor.
- **P2 There is no generator.** The app's TLS takes its entropy from it (`trng_read`). The words must not be
  predictable.
- **P3 Only where the gateware has it.** The MultiCore host has the generator. TRX64-Ultimate and Gideon's bitstream
  do not have it.
- **P4 The ESP32 boot control is missing.** Without its ID 0xE5 `espflash_board.cc` does not arm, and the host's
  ESP32 update says the loader cannot be entered.

## §2 Scenarios

| # | Solves | Scenario | Test |
|---|---|---|---|
| T1 | P2 | The registers as `trng.v` reads them: ID 0x52, version 2, status 0x11 (GAP 0), RCT_C 81, APT_C 824 (+9 0x38, +A 0x03). Every other address reads 0. Only bits 3:0 are decoded. | `trng::tests::trng_registers_as_trng_v_reads_them` |
| T2 | P2 | +4..+6 and a peek do not take the word. A read of +7 takes it, and the next word is ready at once. The bytes are little endian. OS words change. | `trng::tests::trng_reading_7_takes_the_word_and_makes_the_next`, `trng_os_words_change` |
| T3 | P2 | A source that stops: status 0x16 (FAIL, RCT, start-up passed), the data bytes read 0. Reset clears it. | `trng::tests::trng_a_stopped_source_fails_until_reset` |
| T4 | P1, P3, P4 | `--trx-io --icap`: the UART at +0x00-0x0F only. The boot control at +0x10: ID 0xE5 and version 1 at +0x12/+0x13, +0x10 0 and +0x11 0x01 after reset (flowctrl's boot 1, enable 0, not driven); a write of 0x55 at +0x10 reads back 0x05 there and 0x07 at +0x11; +0x13 is read only. The generator is at +0x20, and its words change. +0x2B, +0x30 and +0xF2 read 0. A write at +0x10 or +0x13 does not reach the UART. The FPGA reset clears +0x10 and keeps both blocks. `--trx-io` without a MultiCore run: +0x10-0xFF read 0. Without `--trx-io`: +0x20 is the UART again. | `wifi::tests::wifi_trx_page_has_the_uart_16_bytes_and_the_trng`, `wifi_window_repeats_and_install_maps_it` |
| T5 | P2 | The host app (rel035-int) gets past the F5 Download gate with `--trx-io=on --icap --net user`. | TRX64U-MultiCore `tests/hostapp/emu_t328.sh`, by hand |

## §3 Decision

- **D1 Inside `Wifi`.** The IO map decodes 256-byte grains (`IO_GRAIN`), so one device owns the page.
  `Wifi::slot` chooses the block for an offset. Off `--trx-io` the UART answers everywhere (Gideon). On `--trx-io`
  the UART answers at +0x00-0x0F, the boot control at +0x10-0x1F and the generator at +0x20-0x2F when present, and
  0 everywhere else, with writes dropped. `map.get::<Wifi>()` is unchanged.
- **D2 The register model is `devices/trng.rs` `Trng`.** It has the registers and no timing. The status is
  READY | start-up passed from reset. A read of +7 takes the word and draws the next one from `getrandom::u32`,
  the host OS's entropy. No sample is lost while a word waits, so GAP (+2 b5) stays 0. There is no seed, so no run
  can repeat another run's words. A failure of `getrandom` becomes the repetition count test's failure (a stuck ring
  raises the same failure on the board): FAIL and RCT set, no word, until reset.
- **D3 Only in a MultiCore run** (`cfg.multicore_host()`: `--icap`, the host app, or `--core`, a core app on the
  host's static part; both need `--trx-io`). `--trx-io` alone also stands for TRX64-Ultimate, whose decode has no
  `r_esp` and no `r_trng`.
- **D4 The FPGA reset keeps the generator** (it is the bitstream's) and restarts it like `rst`.
- **D5 The ESP32 boot control is a stub** (Alex, 2026-12-18: stub it). The registers read as `esp_ctl.v` reads them:
  +0 the ARM, INV_BOOT and INV_DIS bits a write sets, +1 the pin levels (flowctrl b4 XOR INV_BOOT, b5 XOR INV_DIS)
  and ARM in b2, +2 0xE5, +3 1, the rest 0. Only +0 takes a write. The FPGA reset clears +0. The pins are not
  modelled: UE2's module model follows the flow bits as on Gideon's board, ARM set or not.

## §4 Out

- The ring oscillators, the health tests and their timing: no start-up delay (1024 samples × 128 clocks after reset).
  No 32-sample refill after +7: READY is set again at once. The app polls +2 anyway.
- The ESP32 pins behind the boot control (D5): high-Z until ARM on the board, not gated in UE2. The host's ESP32
  update through UE2's ROM loader model has not been run.

## §5 Proof

- `cargo test -p ue2-core --lib -- trng wifi`: 30 passed (T1-T4). `cargo test --workspace --locked`: all pass.
- T5 (2026-12-18, rel035-int adfdca0c5, `emu_t328.sh`, before D5): "tests/hostapp/emu_t328: all flows passed". The
  log has "https: DRBG seeded from TRNG" and "github.com: TLSv1.3 TLS1-3-AES-128-GCM-SHA256, the chain checked against
  the built-in roots". The F5 picture at 480p and 1080p shows "Download, 25 entries from trx64-mc/registry".
- T5 again on v0.8.1 (7ddf3c56, by the MultiCore session, same host image): all flows pass at 480p60, 720p60 and
  1080p60, with the repair flow. Of the 29 pictures only the header's version chip differs (the stamped commit). The
  flow does not use the ESP32 boot control; no ESP32 update was run.
