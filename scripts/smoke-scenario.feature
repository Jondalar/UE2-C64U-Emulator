# S50 T4 (scripts/smoke-scenario.sh): C64RE's notation against the booted firmware. The PRG is written by the script:
# BASIC `10 SYS2064`, then at $0810 LDA #$2A / STA $C000 and a loop at $0815 that counts $D020 up. The menu is
# driven by C64 keys; the rocker needs --trx-io (smoke-scenario-more.feature). 3.16 on an erased flash starts in NTSC:
# the second scenario's `# model:` sets PAL before its Given, the third switches to PAL at its end (S50 D4).
# by: llm
Feature: S50 smoke

Scenario: BASIC answers a typed line
  Given a bare machine
  When I wait until the screen shows "READY." within 600 frames
  Then the screen shows "READY."
  When I type "PRINT 6*7{RETURN}"
  And I wait 10 frames
  Then the screen shows " 42"
  When I type "POKE 49152,42{RETURN}"
  And I wait 10 frames
  Then $C000 is $2A
  And $C000 is $2A throughout the next 20 frames
  And the console shows "*** Ultimate 64-II"
  And the keyboard feels fine

Scenario: a PRG through the firmware's REST API
  # model: c64-pal
  Given the medium "smoke-scenario.prg"
  When I wait until the CPU reaches $0815 within 600 frames
  Then the CPU is at $0815
  And $C000 is $2A
  When I capture "running"
  And I wait 2 frames
  Then $C000 is one of $2A, $2B
  And $D020@io is not $00

Scenario: the Ultimate's menu
  Given a bare machine
  When I wait until the screen shows "READY." within 600 frames
  And I press the menu button
  And I wait until the menu shows "Flash Disk" within 200 frames
  Then the menu shows "Ultimate 64-II"
  When I hold the key "CRSR_DN" for 3 frames
  And I wait 20 frames
  And I hold the key "RUN_STOP" for 3 frames
  And I wait until the screen shows "READY." within 100 frames
  And I capture "menu closed"
  Then the screen shows "READY."
  When the machine switches to c64-pal
  And I wait 10 frames
  Then the screen shows "READY."
