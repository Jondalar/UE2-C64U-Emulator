#!/usr/bin/env node
// S50 T1: what C64RE's own parser makes of every vocabulary sample and of the refused constructs, as the reference
// `scenario::tests` compares ue2emu's port with. Reads C64RE's built parser; writes the golden file.
//
//   node scripts/scenario-golden.mjs <C64ReverseEngineeringMCP checkout, built (dist/)> [out.json]
//
// The samples are wrapped into features exactly as C64RE's smoke-814 does (scripts/smoke-814-scenario-recorder.mjs).
// Default output: crates/ue2emu/src/scenario/c64re-golden.json. The checkout's commit goes into the file.

import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join, resolve, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const [c64re, outArg] = process.argv.slice(2);
if (!c64re) {
  console.error("usage: node scripts/scenario-golden.mjs <C64RE checkout> [out.json]");
  process.exit(2);
}
const root = resolve(c64re);
const here = dirname(fileURLToPath(import.meta.url));
const out = outArg ?? join(here, "../crates/ue2emu/src/scenario/c64re-golden.json");
const { parseFeature } = await import(pathToFileURL(join(root, "dist/project-knowledge/scenario-gherkin.js")));
const { VOCABULARY } = await import(pathToFileURL(join(root, "dist/project-knowledge/scenario-vocabulary.js")));
const commit = execFileSync("git", ["-C", root, "rev-parse", "--short=8", "HEAD"]).toString().trim();

// smoke-814's wrapping.
const wrap = (v) =>
  v.section === "header" && !/^Scenario:/.test(v.sample)
    ? `${v.sample}\nScenario: s\n  Given a bare machine\n  When I wait 1 frames\n  Then it works\n`
    : v.section === "header"
    ? `${v.sample}\n  Given a bare machine\n  When I wait 1 frames\n  Then it works\n`
    : v.section === "given"
    ? `Scenario: s\n  Given a bare machine\n  ${v.sample.replace(/^Given /, "And ")}\n  When I wait 1 frames\n  Then it works\n`
    : v.section === "criterion"
    ? `Scenario: s\n  Given a bare machine\n  When I wait 1 frames\n  ${v.sample}\n`
    : `Scenario: s\n  Given a bare machine\n  ${v.sample}\n  Then it works\n`;

const S = (body) => `Scenario: s\n  Given a bare machine\n${body}`;
const extra = [
  // The constructs C64RE refuses (S50 §2 "a line C64RE refuses is refused").
  ["Background", "Feature: f\n  Background:\n    Given a bare machine\n  Scenario: s\n    Given a bare machine\n    When I wait 1 frames\n    Then $0400 is $01\n"],
  ["Scenario Outline and Examples", "Scenario Outline: o\n  Given a bare machine\n  When I wait <n> frames\n  Then it works\n  Examples:\n    | n |\n    | 1 |\n"],
  ["a tag", "@smoke\n" + S("  When I wait 1 frames\n  Then it works\n")],
  ["But", S("  When I wait 1 frames\n  Then it works\n  But $0400 is $01\n")],
  ["a table", S("  When I wait 1 frames\n    | a | b |\n  Then it works\n")],
  ["a docstring", S('  When I wait 1 frames\n    """\n    text\n    """\n  Then it works\n')],
  ["a start never released", S('  When I start holding the key "SPACE"\n  And I wait 2 frames\n  Then it works\n')],
  ["a joystick never released", S("  When I start holding joystick 2 fire\n  Then it works\n")],
  ["a release not held", S('  When I release the key "A"\n  And I release joystick 1\n  Then it works\n')],
  ["held twice", S('  When I start holding the key "A"\n  And I start holding the key "A"\n  And I hold the key "A" for 2 frames\n  And I release the key "A"\n  Then it works\n')],
  ["a wait until without within", S("  When I wait until the drive is idle\n  Then it works\n")],
  ["no Given", "Scenario: s\n  When I wait 1 frames\n  Then it works\n"],
  ["no When", "Scenario: s\n  Given a bare machine\n  Then it works\n"],
  ["no Then", "Scenario: s\n  Given a bare machine\n  When I wait 1 frames\n"],
  ["a When that is prose", S("  When the game starts\n  Then it works\n")],
  ["outside any Scenario", "Feature: f\n  A description line\nScenario: s\n  Given a bare machine\n  When I wait 1 frames\n  Then it works\n"],
  // Forms and their errors.
  ["comments and quotes", S('  When I type "LOAD{QUOTE}#1{QUOTE}"   # by: llm\n  And I type "{CLEAR}{NOPE}a(b)"\n  Then $0400 is $01 # trailing\n')],
  ["checks", S("  When I wait 1_000 cycles\n  Then $D020@io is not $0E\n  And $D020 is one of $01, 2, 0x03\n  And $0400 is $01 $02 $03\n  And the CPU is at $E5CD\n  And $D01C@io is $04 at every frame for 600 frames at raster line 250\n  And $D020 is one of $01, $02 throughout the next 10 frames\n")],
  ["check errors", S("  When I wait 1 frames\n  Then $D020 is not $01 $02\n  And $10000 is $01\n  And $D020@vic is $01\n  And $D020 is $100\n  And $FFFF is $01 $02\n  And the CPU is at nowhere\n  And the screen shows \"  \"\n  And $D020 is $01 throughout the next 0 frames\n  And $D020 is $01 throughout 5 frames\n  And the CPU is at $1000 throughout the next 5 frames\n  And $D020 is $01 throughout the next 5 frames at raster line 2000\n")],
  ["prose checks", S("  When I wait 1 frames\n  Then $D020 is blue\n  And the intro plays\n")],
  ["step errors", S('  When I wait 0 frames\n  And I hold the key "FOO" for 3 frames\n  And I hold the key "A" for 0 frames\n  And I hold joystick 3 up for 2 frames\n  And I hold joystick 2 sideways for 2 frames\n  And I hold joystick 2 up for 0 frames\n  And I start holding joystick 2 up for 3 frames\n  And I hold the key "A"\n  And I wait until the moon rises within 10 frames\n  And I wait until $D020 is 300 within 10 frames\n  And I wait until the CPU reaches home within 10 frames\n  And I wait until the screen shows "" within 10 frames\n  And I insert the disk\n  And the machine switches\n  And I capture\n  And I wait 5\n  Then it works\n')],
  ["steps", S('  When I hold the keys "L_SHIFT+RUN_STOP" for 2 frames\n  And I hold the key "a, b" for 1 frame\n  And I hold joystick 1 up+left, fire for 4 frames\n  And I wait until "score" changes within 100 frames\n  And I turn to the side "b.d64"\n  And I swap in disk "c.d64"\n  And I capture "  "\n  And I read the series "0x0400:$10", "$D020@io" every 5 frames for 50 frames at raster line 100\n  And I read the series "$D020" and "$D021" every frame for 1 frames\n  Then it works\n')],
  ["series errors", S('  When I read the series $D020 every frame for 10 frames\n  And I read the series "$D020:0" every frame for 10 frames\n  And I read the series "$D020:300" every frame for 10 frames\n  And I read the series "$FFFF:2" every frame for 10 frames\n  And I read the series "$D020" every 20 frames for 10 frames\n  And I read the series "$D020" every frame for 60000 frames\n  And I read the series "$D020@vic" every frame for 10 frames\n  And I read the series\n  Then it works\n')],
  ["regions", S('  And the region "score" covers 37,1 to 30,1\n  And the region "big" covers 0,0 to 40,1\n  And the region covers\n  When I wait until "score" shows "00" within 10 frames\n  Then it works\n')],
  ["headers", "# targets: finding/a, finding/b\n# mask: cycles\nScenario: one\n# model: c64-ntsc\n# targets: x\n  Given a bare machine\n# mask: late\n# model: c64-pal\n  When I wait 1 frames\n  Then it works\nScenario: two\n  Given the disk \"game.d64\"\n  When I wait 2 frames\n  Then it works\n"],
  ["a medium in single quotes", "Scenario: s\n  Given the cart 'x.crt'\n  When I wait 1 frames\n  Then it works\n"],
];

const norm = (r) => ({
  scenarios: r.scenarios.map((s) => ({
    name: s.name,
    targets: s.targets,
    origin: s.origin,
    steps: s.steps,
    regions: s.regions.map((g) => ({ name: g.name, rect: g.rect, text: g.text })),
    criteria: s.criteria.map((c) => ({ text: c.text, line: c.line, afterSteps: c.afterSteps, ...(c.check ? { check: c.check } : {}) })),
    mask: s.mask,
    line: s.line,
    ...(s.model ? { model: s.model } : {}),
  })),
  issues: r.issues.map((i) => ({ line: i.line, message: i.message })),
});

const cases = [
  ...VOCABULARY.map((v) => ({ name: `vocabulary ${v.section}: ${v.form}`, sample: v.sample, src: wrap(v) })),
  ...extra.map(([name, src]) => ({ name, src })),
].map((c) => ({ ...c, ...norm(parseFeature(c.src)) }));

writeFileSync(out, JSON.stringify({ c64re: commit, cases }, null, 1) + "\n");
console.log(`${cases.length} cases from C64RE ${commit} -> ${out}`);
