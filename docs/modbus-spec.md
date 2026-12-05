# SKI-70 Modbus RTU: how the controller talks to the drive

This is the single reference for the controller's Modbus link. The code that
implements it: `Software/src/vfd.rs` (schedule, the only code that talks to the
drive), `Software/src/modbus.rs` (framing and one exchange at a time),
`Software/src/config.rs` (every constant). If this document and the code
disagree, that is a bug in one of them; fix it.

Every statement carries a tag:

- **[V]** verified on this drive, 2026-12-05 (bench, USB-RS485 and the ESP's own link).
- **[D]** from the SAKO documents (SKI780 protocol document, SKI-70 manual p. 78), not yet verified on this drive.
- **[A]** an assumption or a design choice.

Background and the history of what went wrong: `docs/postmortem-vfd-modbus.md`.

## 1. Ownership

- Exactly one task, `vfd::task`, owns the UART and the Modbus driver **[A]**. Nothing else can send on the bus. No other code may call `SkiVfd` methods.
- The rest of the firmware states what it wants and reads a snapshot: `vfd::run(hz)`, `vfd::set_target_hz(hz)`, `vfd::stop(kind)`, `vfd::status()`. These are cheap, never block, and are safe to call every control tick.
- The control tick (`ADC_SAMPLE_MS` = 500 ms) is unrelated to bus traffic. Bus traffic follows section 6 only.
- Nothing may write to UART0 other than the driver. The log goes to USB-Serial-JTAG only (`esp-println` feature `jtag-serial`; the default "auto" would fall back to UART0 and put log text on the bus) **[A]**.

## 2. Physical and serial settings

| Item | Value | Tag |
|---|---|---|
| Transceiver | Waveshare onboard SP3485, RC auto-direction, not isolated | [A] (board docs) |
| UART | UART0, TX = GPIO44 (to DI), RX = GPIO43 (from RO) | [V] |
| Wires | A, B and GND to the drive's RS485 terminals; correct polarity is the one that idles high and gives replies (swapped gave garbage) | [V] |
| Format | 9600 baud, 8 data bits, no parity, 1 stop bit | [V] |
| Slave address | 1 | [V] |
| Protocol | Standard Modbus RTU (Pd-05 = 1) | [V] |
| Echo | None seen on the receive line | [V] |

## 3. Drive parameters the firmware relies on

The firmware never writes drive parameters. Set them on the keypad. Pd settings
have been seen to reset after power cuts: recheck them after any outage.

| Parameter | Value | Why | Tag |
|---|---|---|---|
| P0-02 | 2 | Run/stop commands come from comms | [V] |
| P0-03 | 9 | Speed setpoint comes from comms | [V] |
| P0-10 | 50 Hz | Maximum frequency; the speed setpoint is a percentage of this | [V] (read 5000) |
| P0-12 | 50 Hz | Upper frequency limit | [V] (read 5000) |
| P0-14 | 0 Hz currently | Lower frequency limit. The firmware enforces its own 35 to 50 Hz range regardless | [V] (read 0) |
| Pd-00 | 5 | 9600 baud | [V] |
| Pd-01 | 3 | 8N1 | [V] |
| Pd-02 | 1 | Address | [V] |
| Pd-03 | 2 ms | Response delay (range 0 to 20 ms) | [D] |
| Pd-04 | 0.0 s (off) | Comms timeout; see section 9 for the intended failsafe | [D] |
| Pd-05 | 1 | Standard Modbus. 0 = non-standard: read replies carry one extra byte, which this driver does not accept | [D] |

Drive accel and decel are currently 20 s (P0-17 and P0-18 read 200) **[V]**. The
firmware assumes 5.5 s (`VFD_ACCEL_MS`, `VFD_DECEL_MS`): **open issue**, see section 10.

## 4. Frame format

- Modbus RTU. CRC16 (polynomial 0xA001, initial 0xFFFF), low byte first **[V]**.
- A frame starts after at least 3.5 character times of silence (about 3.6 ms at 9600 baud) **[D]**.
- Function codes used: 0x03 read holding registers, 0x06 write single register **[V]**. Nothing else is sent.
- Read request: `addr 03 reg_hi reg_lo count_hi count_lo crc_lo crc_hi`. Reply: `addr 03 byte_count data… crc`. We ask for at most 5 registers; the SKI780 document allows up to 12 but not across the end of a parameter group **[D]**.
- Write request and reply: the reply echoes the request (8 bytes) **[V]**.
- Exception reply: `addr (func | 0x80) code crc`. Code 03 (illegal data value) was returned for reads of 0x3000 and 0x8000 with a count of 2 **[V]**; those addresses are single registers in the SKI780 document **[D]**.
- The driver reads the reply by its length byte, so an exception is reported as an error and is not mistaken for a timeout.

## 5. Register map

Wire addresses equal the vendor document's hex addresses: no +1 offset **[V]**.

| Address | Access | Meaning and scaling | Tag |
|---|---|---|---|
| 0x2000 | write | Command: 1 = run forward, 6 = decel stop, 5 = free (coast) stop. 7 = fault reset exists but is unused | 1 and 6 [V]; 5 and 7 [D] |
| 0x1000 | write | Speed setpoint, in hundredths of a percent of P0-10 (0 to 10000). Hz = value / 10000 x P0-10. 2000 gave 10.00 Hz | [V] |
| 0x7000 to 0x7004 | read | U0-00 running frequency (0.01 Hz), U0-01 set frequency (0.01 Hz), U0-02 bus voltage (0.1 V), U0-03 output voltage (1 V), U0-04 output current (raw value; 0.01 A assumed) | layout [V]; current unit [A] |
| 0xF00A to 0xF00E | read | P0-10 max frequency, P0-11 (unused), P0-12 upper limit, P0-13 (unused), P0-14 lower limit, all in 0.01 Hz | [V] |

Not used by the firmware:

- 0x3000 (run status) and 0x8000 (fault code): to be read with a count of 1 **[D]**; never tried.
- 0x1F00 (password check, a correct write returns 8888H) and 0x1F01 (parameter initialise, within 30 s of a password check): **never written** **[D]**.
- P-group parameters at 0xF0xx are stored in EEPROM, which has limited endurance; the same parameters at 0x0xxx are RAM-only. **No periodic write may target 0xF0xx** **[D]**. Our only periodic writes go to 0x1000 and 0x2000.

## 6. Timing and scheduling

All constants are in `config.rs` (block "VFD request schedule").

### One exchange

1. Discard anything in the receive FIFO (a late reply to something earlier).
2. Send the whole request in one contiguous burst, then flush.
3. Wait one character time (about 1.1 ms), then discard the receive FIFO again (an auto-direction transceiver can hand our own bytes or a switching glitch back).
4. Read the reply until the response timeout: first 3 bytes, then the rest as given by the length byte.
5. Check address, function, CRC. Exceptions become errors.

| Constant | Value | Meaning |
|---|---|---|
| `VFD_RESPONSE_TIMEOUT_MS` | 300 | Replies take about 20 ms **[V]** |
| `VFD_CMD_GAP_MS` | 250 | Quiet time before a run or stop command, or the speed write that starts a run |
| `VFD_POLL_GAP_MS` | 2000 | Quiet time before routine traffic **[A]** |
| `VFD_MONITOR_MS` | 2000 | Monitor refresh |
| `VFD_FREQ_WRITE_MS` | 4000 | Routine speed update while running |
| `VFD_FREQ_DEADBAND_HZ` | 0.1 | Smallest speed change worth sending |
| `VFD_RETRIES` | 2 | Extra tries per failed exchange, `VFD_RETRY_BACKOFF_MS` = 500 ms apart; after that it keeps trying every `VFD_POLL_GAP_MS` |
| `VFD_COMMS_LOST_MS` | 8000 | No good reply for this long means comms lost; one dropped frame is not |

Spacing is measured from the end of the previous exchange. The 2 s routine
spacing is a **conservative choice [A]**, not a documented requirement: 1 request
per 2 s ran 9+ minutes clean, 1 per second did not, and no SAKO document gives a
rate limit (postmortem, "What remains unknown").

### Priority order (what `vfd.rs` sends next)

1. A stop the drive has not acknowledged (coast beats decel).
2. The drive's parameters (P0-10/12/14), needed before any run or speed write.
3. To start: the speed setpoint first, then the run command.
4. Whichever is due first: a routine speed update (running, speed changed by at least the deadband) or the monitor read.

If a stop is wanted and not yet acknowledged, it is retried every 2 s until acknowledged.
After the retries are used up the task treats the drive's state as unknown:
a wanted stop is re-sent, a wanted run is re-established (speed, then run).

## 7. What the controller does with it

- **Start** needs comms up (a good reply within 8 s) **and** the drive's limits known, otherwise it faults with `ModbusCommsLost` before counting a start. It then calls `vfd::run(max)`; `vfd.rs` sends speed, then run.
- **Running and UnloadIdle:** `vfd::set_target_hz(hz)` every tick (sent at the throttled rate). If comms are lost for more than 8 s: `ModbusCommsLost` fault.
- **Stopping:** `vfd::stop(Decel)` every tick (idempotent), then waits `VFD_DECEL_MS` plus `UNLOAD_STOP_MS`.
- **Faults:** `vfd::stop(Coast)`.
- **Limits:** the controller uses the tighter of the drive's own limits and its own 35 to 50 Hz range.
- A single failed exchange never faults the controller by itself.

## 8. Failure behaviour: what to expect

- Drive silent while stopped: monitor and limits retry every 2 s, the UI shows the VFD as unreachable, a start is refused with the comms fault.
- Drive silent while running: the controller faults after 8 s and asks for a coast stop, which **cannot be delivered while the drive is silent**. The motor keeps its last speed. Only the X1 hardware stop and the drive's own comms timeout (Pd-04) are independent of Modbus. See section 9.
- Controller reboot: the first thing `vfd.rs` does is send a coast stop until the drive acknowledges it.

## 9. Failsafes that do not depend on the bus

- **X1 hardware enable** on the piggyback (README, "Hardware stop on X1"). Optional: only valid if J10 is wired to X1 and P4-00 / P4-35 are set as documented.
- **Pd-04 comms timeout** **[D]**: if set to a non-zero value, the drive reports Err16 when the gap between communications exceeds it. Recommended once comms are reliable: about 10 s, because routine traffic is about every 2 s. Not set today. Whether Err16 also stops the motor depends on the drive's fault action; confirm in the manual before relying on it.

## 10. Known unknowns

1. **The drive's RS485 goes silent for minutes at a time** (both with the ESP and with a USB adapter); a drive power cycle clears it. Cause unknown. See the postmortem.
2. Whether the 2 s routine spacing is needed, and what the real limit is.
3. Drive accel / decel (20 s) versus the firmware's 5.5 s assumption. Either set P0-17 / P0-18 to 55 on the drive or make the firmware wait for the real ramp (the monitor gives the running frequency).
4. Output current unit (the raw value read 742 at 10 Hz; 7.42 A if 0.01 A).
5. 0x3000 and 0x8000 with a count of 1 (run state and fault code).
6. The new scheduler has not yet run on the real bus (as of this document).

## 11. Tools

- `tools/vfd_probe.py`: read-only probe through a USB-RS485 adapter (or the ESP in bridge mode). Options: `--raw`, `--scan`, `--sniff`, `--settle`.
- `Software/src/bin/rs485_bridge.rs`: transparent USB to the ESP's RS485. Flash it to test the ESP's own transceiver from a PC.
- `Software/src/bin/modbus_poll.rs`: raw, read-only experiments.
- `Software/src/bin/vfd_run_test.rs`: **runs the motor** at 10 Hz for 10 s.
- `Software/tools/vfd_sim.py`: Modbus slave that behaves as in section 5, for testing without the drive.

## 12. Sources

- SKI780 RS485 protocol document (addresses, Fd/Pd parameters, password and initialise): https://www.forum.linuxcnc.org/media/kunena/attachments/31178/ski-780-rs485.pdf
- SKI-70 manual, page 78 (Pd group): https://www.manualslib.com/manual/2630431/Sako-Ski-70.html?page=78
- SKI600 manual, pages 137 and 151 (FB group, RTU framing): https://www.manualslib.com/manual/2755377/Sako-Ski600.html
- Bench evidence: `docs/postmortem-vfd-modbus.md`.
