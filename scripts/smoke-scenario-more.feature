# S50 T4, the other answers (scripts/smoke-scenario.sh): a check that fails, a sweep, and the rocker on a machine
# without the TRX block.
Feature: S50 smoke, failures and sweeps

Scenario: a check that fails
  Given a bare machine
  When I wait until the screen shows "READY." within 600 frames
  Then $C000 is $99

Scenario: a swept key
  # model: c64-pal
  Given a bare machine
  When I wait until the screen shows "READY." within 600 frames
  And I hold the key "A" for 2 frames
  And I wait 5 frames
  Then the screen shows "READY."

Scenario: the rocker without the TRX block
  Given a bare machine
  When I wait 10 frames
  And I use the rocker "down"
  Then the menu shows "Flash Disk"
