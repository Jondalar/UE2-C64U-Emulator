#!/usr/bin/env bash
# S50 T4: `ue2emu scenario` against Gideon's 3.16 firmware on a U64-II (docs/specs/S50-feature-scenarios.md,
# docs/status/scenarios.md).
#
#   scripts/smoke-scenario.sh
#
# Runs, each scenario on its own fresh machine (an erased flash, --c64-roms):
#   smoke-scenario.feature        READY. and a typed line, POKE and a memory check (also over 20 frames), the console;
#                                 a PRG through REST runners:run_prg, a PC breakpoint, a capture; the menu button,
#                                 keys in the menu and `the menu shows` -> exit 0, 3 PASS, one unchecked line
#   smoke-scenario-more.feature   a check that fails -> exit 1 and its line; `--sweep 2` of a key press -> 2 runs;
#                                 the rocker without --trx-io -> ERROR, exit 2
#   a feature with a bad line     -> exit 2, PARSE, nothing runs
#
# Firmware: $UE2_SCENARIO_FIRMWARE (default ~/Downloads/ultimate_3.16/update_v3.16-6-ga7c16e895.ue2, Gideon's 3.16
# release), roms from $UE2_FIRMWARE (default firmware/1541ultimate under the repo root). Part of scripts/gate.sh. Everything lives in a new scratch directory under run/ (UE2_SMOKE_DIR
# sets another parent), removed after a pass, kept after a failure. UE2_SMOKE_NO_BUILD=1 skips cargo build.

set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
fw=${UE2_FIRMWARE:-$repo/firmware/1541ultimate}
ue2=${UE2_SCENARIO_FIRMWARE:-$HOME/Downloads/ultimate_3.16/update_v3.16-6-ga7c16e895.ue2}
roms=$fw/roms
if [[ ! -f $ue2 || ! -f $roms/chars.bin ]]; then
    echo "need $ue2 (set UE2_SCENARIO_FIRMWARE) and $roms (set UE2_FIRMWARE)" >&2
    exit 2
fi
if [[ ${UE2_SMOKE_NO_BUILD:-} != 1 ]]; then
    cargo build --release --manifest-path "$repo/Cargo.toml" -p ue2emu
fi
bin=${CARGO_TARGET_DIR:-$repo/target}/release/ue2emu

parent=${UE2_SMOKE_DIR:-$repo/run}
mkdir -p "$parent"
dir=$(mktemp -d "$parent/smoke-scenario.XXXXXX")
echo "scratch directory: $dir"
cp "$repo/scripts/smoke-scenario.feature" "$repo/scripts/smoke-scenario-more.feature" "$dir/"
cd "$dir"

# The PRG: BASIC `10 SYS2064`, then LDA #$2A / STA $C000 and a loop at $0815 that counts $D020 up.
printf '\x01\x08\x0b\x08\x0a\x00\x9e2064\x00\x00\x00\x00\x00\x00\xa9\x2a\x8d\x00\xc0\xee\x20\xd0\x4c\x15\x08' \
    >smoke-scenario.prg

fail() {
    echo "FAIL: $*"
    echo "kept: $dir"
    exit 1
}

scenario() {
    "$bin" scenario --headless --firmware "$ue2" --roms "$roms" --c64-roms --speed max "$@"
}

# expect_json FILE PYTHON-EXPRESSION...: each expression, over the parsed `--json` answer `d`, must be true.
expect_json() {
    local file=$1
    shift
    python3 - "$file" "$@" <<'EOF' || fail "$file: $(head -c 2000 "$file")"
import json, sys
d = json.load(open(sys.argv[1]))
for e in sys.argv[2:]:
    if not eval(e):
        print("not true:", e)
        sys.exit(1)
EOF
}

start=$SECONDS
rc=0
scenario smoke-scenario.feature --json >main.json 2>main.err || rc=$?
((rc == 0)) || fail "smoke-scenario.feature: exit $rc, want 0 ($(tail -n 5 main.err))"
expect_json main.json \
    'd["exitCode"] == 0 and d["parseErrors"] == []' \
    '[r["verdict"] for r in d["results"]] == ["PASS", "PASS", "PASS"]' \
    '[u["text"] for u in d["results"][0]["unchecked"]] == ["the keyboard feels fine"]' \
    'len(d["results"][0]["checks"]) == 5 and all(c["pass"] for r in d["results"] for c in r["checks"])' \
    'd["results"][1]["checks"][0]["actual"] == "PC $0815"' \
    '[r["model"] for r in d["results"]] == ["c64-ntsc", "c64-pal", "c64-pal"]'
for png in "captures/a PRG through the firmware_s REST API/running.png" "captures/the Ultimate_s menu/menu closed.png"; do
    [[ $(head -c 8 "$png" | xxd -p) == 89504e470d0a1a0a ]] || fail "$png is not a PNG"
done
echo "PASS smoke-scenario.feature: 3 PASS, 1 unchecked line, 2 captures ($((SECONDS - start)) s)"

start=$SECONDS
rc=0
scenario smoke-scenario-more.feature --scenario "fails" >fails.txt 2>fails.err || rc=$?
((rc == 1)) || fail "a failing check: exit $rc, want 1 ($(cat fails.txt))"
grep -q '^FAIL      smoke-scenario-more.feature:[0-9]*  a check that fails' fails.txt || fail "no FAIL line: $(cat fails.txt)"
grep -q '          line [0-9]*: \$C000 is \$99 — got \$' fails.txt || fail "no failed check: $(cat fails.txt)"
rc=0
scenario smoke-scenario-more.feature --scenario "swept" --sweep 2 --json >sweep.json 2>sweep.err || rc=$?
((rc == 0)) || fail "a sweep: exit $rc, want 0 ($(tail -n 5 sweep.err))"
expect_json sweep.json \
    'd["results"][0]["verdict"] == "PASS"' \
    '[w["offset"] for w in d["results"][0]["sweep"]["runs"]] == [0, 9828]' \
    'd["results"][0]["sweep"]["pass"] == 2'
rc=0
scenario smoke-scenario-more.feature --scenario "rocker" >rocker.txt 2>rocker.err || rc=$?
((rc == 2)) || fail "the rocker without --trx-io: exit $rc, want 2 ($(cat rocker.txt))"
grep -q 'only the TRX bitstream decodes the ESP32' rocker.txt || fail "no rocker refusal: $(cat rocker.txt)"
echo "PASS smoke-scenario-more.feature: a failing check exits 1, a sweep of 2 passes, the rocker needs --trx-io ($((SECONDS - start)) s)"

printf 'Scenario: bad\n  Given a bare machine\n  When I wait 1 frames\n  Then it works\n  But it does not\n' >bad.feature
rc=0
scenario bad.feature >bad.txt 2>bad.err || rc=$?
((rc == 2)) || fail "a bad line: exit $rc, want 2 ($(cat bad.txt))"
grep -q '^PARSE     bad.feature:5: ' bad.txt || fail "no PARSE line: $(cat bad.txt)"
grep -q '^0 scenario(s): .*; 1 line(s) did not parse$' bad.txt || fail "the bad feature ran: $(cat bad.txt)"
echo "PASS a bad line: exit 2, nothing ran"

cd "$repo"
rm -rf "$dir"
echo "smoke-scenario: all passed"
