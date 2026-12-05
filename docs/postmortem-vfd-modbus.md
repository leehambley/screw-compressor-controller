# Postmortem: the controller never got a working Modbus link to the SKI-70

Date: 2026-12-05. Baseline: `288b8ba` ("Beeper: errors only…", main at the start of the session).
Work: branch `vfd-usb-probe`, commits `a987562`..`2a7e93b`, 11 files, +1043 / −258 (excluding `CLAUDE.md`).

## Summary

The controller could not control or even read the drive. There were two layers,
and only the first is fully explained.

1. **The firmware was wrong in several independent ways.** Wrong register
   addresses, a misread limits block that would have clamped the drive to 0.2 Hz,
   a request pattern of 2 to 4 requests per second, a single dropped frame
   treated as a fatal fault, and (found by code reading, high severity in the
   standalone installation) log text that would be written onto the RS485 bus
   whenever no USB host is attached. The first four were confirmed against the
   drive and the SKI780 protocol document; all are fixed.
2. **The drive's RS485 goes silent for minutes at a time, independent of what
   talks to it.** The ESP's own transceiver and a USB-RS485 adapter both saw it,
   and a power cycle of the drive cleared it each time. **The cause is not
   established.** Our most likely theory (sustained polling) is only partly
   supported by the data.

Hardware (wiring, polarity, the ESP's RS485 path) was ruled out by direct test.

## What was wrong in the code (confirmed)

All "before" lines are from `288b8ba`.

| # | Defect | Evidence | Fix |
|---|---|---|---|
| 1 | **Wrong register addresses.** Run `8193` (0x2001), frequency `4097` (0x1001), monitor `28673` (0x7001). | The SKI780 protocol doc puts run at 0x2000 and the frequency setting at 0x1000; 0x2001 is digital-output control and 0x1001 is a read-only "running frequency" monitor. Reads at 0x7000 returned `[0, 5000, 5850, 0, 0]` (running, set, bus V, out V, I). The old base 0x7001 is one register off. A 5 s motor run with 0x2000 / 0x1000 worked. | `config.rs`: 0x2000, 0x1000, 0x7000. |
| 2 | **Monitor values mislabeled.** "current" was really bus voltage (585 V shown as 58.5 A) and "bus voltage" was output voltage. | First USB probe printed `50.00 Hz, 58.63 A, 0.0 V bus`. | `read_monitor` decodes U0-00..04 correctly. |
| 3 | **Limits block misread.** Read from 61453 and treated 61455 as the maximum. | 0xF00C..0xF010 returned `[5000, 0, 0, 40, 0]`: P0-12 is the upper limit (50 Hz), P0-14 the lower (0 Hz). The old code would have read 40 / 200 = **0.2 Hz as the drive's maximum**. | One 5-register read from P0-10; max, upper, lower decoded. |
| 4 | **Request storm.** `poll_vfd` every 500 ms, a limits read right behind it while limits were unknown, a frequency write every tick while running, and the stop command on **every tick** for the whole 7.5 s stop. That is 2 to 4 requests per second sustained (`state_machine.rs` 422, 610, 649). | See "What remains unknown": sustained polling coincided with the drive going silent. Causality not proven. | `vfd.rs` schedule: 2 s spacing for routine traffic, speed updates every 4 s, stop sent once and retried. |
| 5 | **One lost frame was fatal.** `set_frequency_hz(...).is_ok()` false → `ModbusCommsLost` fault immediately; no retries. | Code (`state_machine.rs` 610 to 613). Standard master practice is a retry budget and a time window. | Comms lost = no good reply for 8 s. A start needs recent comms and known limits. |
| 6 | **Exception replies looked like timeouts.** Reads waited for the full expected length; a 5-byte exception frame never completed. | Reads of 0x3000 / 0x8000 returned exception 03 and were only visible through the Python probe. | Reply read by its length byte; exceptions reported as errors. |
| 7 | **Stop semantics.** `set_run(false)` sent 5 (coast); the state machine assumes a decel ramp (valve bleed during `VFD_DECEL_MS`). Start order was run, then frequency; we tested frequency, then run. | Command 6 (decel stop) tested clean. | Normal stop = 6, faults = 5; the speed is sent before run. |
| 8 | **Speed scaling implicit.** `Hz * 200` is only right when P0-10 is 50 Hz. | SKI780 doc: setpoint is a percentage of P0-10 in hundredths. | Scaled by the drive's own P0-10. |
| 9 | **HIGH severity for the real installation: log text on the Modbus bus.** `esp-println` default "auto" falls back to UART0 when no USB host is seen, and UART0 TX is the RS485 TX line. Powered from 24 V with no PC (the normal case), every log line (about 300 bytes per 500 ms tick, roughly a third of a 9600-baud bus) goes out on the bus, through the same FIFO as our requests, so it can also land inside a Modbus frame and corrupt it. | `esp-println` source (`auto_printer::use_jtag` checks a USB start-of-frame flag). **Found by code reading, not observed:** USB was always connected on the bench, so it cannot explain the silent periods. | Cargo features: `jtag-serial` only, verified with `cargo tree`. To confirm on hardware: run the old build from 24 V with a listener on the bus. |

Not a cause, despite early suspicion: the async `write_all` / `flush` path
(the monitor read worked through it), the 200 ms timeout, the 20 ms frame gap,
logging as the trigger of silence (the log-free bridge firmware also went
silent), CPU clock, display / I2C / PSRAM setup (a minimal poller behaved the
same), and the ESP's polarity, echo or wiring.

Still **not fixed**: the drive's accel / decel is 20 s (P0-17 / P0-18 read 200),
the firmware assumes 5.5 s (`VFD_ACCEL_MS`, `VFD_DECEL_MS`).

## What remains unknown: why the drive goes silent

Observed, all with the drive's keypad settings correct (Pd-00..05 =
5, 3, 1, 2, 0.0, 1; P0-02 = 2, P0-03 = 9) and wiring unchanged:

| Test | Result |
|---|---|
| USB adapter, plain probe, early | No reply, any baud / format / address 1 to 247. |
| ESP bridge firmware, PC probe, shortly after a drive power cycle | Clean replies, no echo. |
| Raw ESP poller, 1 request/s, after power cycle | 110 good replies (t=92 to 187 s), then none for 150 s. |
| Raw ESP poller, ~5 requests/s | No reply in 112 s (power cycle timing unclear). |
| PC through bridge, 1 request / 2 s | 240 clean replies over 9 minutes. |
| ESP silent 2 min, then single requests every 30 s | Fail, OK (t=150), fail, fail, fail. |
| Drive power-cycled, ESP silent 3 min, then 1 per 5 s | Fail, **2 replies**, then silent. |
| PC through bridge, 1 per 5 s, drive already silent | 45 requests, all no reply (4 min). |
| USB adapter in place of the ESP, drive silent | No reply either: **not the ESP.** |
| Drive power-cycled, adapter 1 per 2.3 s | Replies from ~30 s, 90 consecutive to the end of the log (~4 min). |

What this supports: the silence is in the drive or the bus, not in our driver;
it cleared on every power cycle.

What this does **not** support: a simple rate limit. A 5 s cadence failed after
two replies, while a 2 s cadence ran 9 minutes. A start-up timing or lockout
theory is similarly inconsistent. Possible explanations, none proven:

- **Common-mode / grounding on a non-isolated transceiver** next to a drive.
  This fits "works for a while after power-up, then silent, cleared by power
  cycle". Test: DC volts from the ESP's GND to the drive's RS485 GND, and from
  A and B to GND, while silent. Fix: isolated RS485.
- **A drive-side RS485 stack that hangs** on something we send, for example a
  frame arriving right after its own reply, or an overrun. Test: record the
  traffic at the moment it stops (a second receiver on the bus).
- **Idle-bus bias / termination** (floating bus after our driver releases).

The original 2026-09-09 notes recorded "hard Modbus Timeout with correct
settings". With hindsight some of those tests may simply have hit the drive
while it was silent.

## What we would do differently

- Re-run the known-good control (bridge plus PC probe) after every failure,
  before changing firmware. Several of my edits (timeouts, gaps, blocking TX)
  chased a state the drive was in, not a code fault.
- Do not combine a power cycle with a "recovery" test. Two of the tests above
  are confounded.
- Record the drive's state (alive / silent) alongside every experiment, with
  a continuous log through the whole session.
- Start from a tool that can see both directions on the bus (a sniffer) so the
  moment of failure is captured instead of inferred.

## Follow-ups

1. Flash and soak-test the new `vfd.rs` firmware on the real bus; log every
   exchange result with timestamps.
2. Measure common-mode voltages at the moment the drive goes silent; decide on
   isolated RS485 for the piggyback.
3. Capture the failure with a second receiver on the bus.
4. Set the drive's accel / decel to 5.5 s, or make the firmware wait for the
   real ramp (read the running frequency).
5. Consider Pd-04 (comms timeout, Err16) as a drive-side failsafe once comms
   are reliable.
6. Read the run state (0x3000) and fault code (0x8000) with a register count
   of 1; the earlier reads used 2 and returned exception 03.
