//! Configurable constants. See CLAUDE.md for rationale on each value.

// Pressure thresholds (bar). Re-tuned 2026-09-10 — P_MODULATE_START_BAR
// (the PID's actual setpoint, see state_machine::Controller::new) was
// 6.5, well below the system's documented 8 bar operating pressure (see
// CLAUDE.md "System"); P_UNLOAD_BAR/P_MAX_FAULT_BAR didn't leave headroom
// above it either. Now: setpoint 8.0, unload-idle threshold 9.0, hard
// fault 9.5 — under the compressor's 10 bar rating.
pub const P_UNLOAD_BAR: f32 = 9.0;
pub const P_MAX_FAULT_BAR: f32 = 9.5;
pub const P_MIN_BUILD_BAR: f32 = 2.0;
pub const P_MODULATE_START_BAR: f32 = 8.0;

// Operator-adjustable PID setpoint (HMI nSetPoint, bSetPointMinus/Plus).
// P_MODULATE_START_BAR is now just the first-boot default; the live value
// is persisted alongside the counters (storage.rs). The restart and
// unload-idle thresholds follow it rather than staying fixed, so a lower
// setpoint doesn't leave the compressor waiting for a 6 bar restart point
// it would never fall to:
//   restart (Idle -> start)  = setpoint - LOAD_HYSTERESIS_BAR   (8.0 -> 6.0, as before)
//   unload-idle threshold    = min(setpoint + UNLOAD_MARGIN_BAR, P_UNLOAD_BAR)
// SETPOINT_MAX_BAR stays a step below P_UNLOAD_BAR so there's always room
// between the setpoint and the unload-idle/fault thresholds above it.
pub const SETPOINT_MIN_BAR: f32 = 4.0;
pub const SETPOINT_MAX_BAR: f32 = 8.5;
pub const SETPOINT_STEP_BAR: f32 = 0.5;
pub const LOAD_HYSTERESIS_BAR: f32 = 2.0;
pub const UNLOAD_MARGIN_BAR: f32 = 1.0;
// Setpoint is written to flash this long after the last +/- press, so
// tapping through several steps costs one flash write, not one per tap.
pub const SETPOINT_PERSIST_DELAY_MS: u64 = 5_000;

// Temperature thresholds (°C). Rotor housing / oil temp probe (not yet
// physically installed — missing from the schematic entirely, see
// CLAUDE.md "Known firmware gap"). T_ROTOR_MAX_C is a hard cutoff:
// industry shutdown setpoints for oil-flooded rotary screw compressors
// typically run 100-115°C, so 105 sits comfortably mid-range.
// T_ROTOR_SAFE_RESET_C is the dismissible-cooldown re-arm point —
// state_machine::Controller::clear_fault refuses to clear a RotorOverTemp
// fault until the probe reads back down to this, not just below the trip
// point, so an operator can't immediately re-fault the machine right at
// the boundary.
pub const T_ROTOR_MAX_C: f32 = 105.0;
pub const T_ROTOR_SAFE_RESET_C: f32 = 90.0;
pub const T_MOTOR_DERATE_START_C: f32 = 100.0;
pub const T_MOTOR_DERATE_FULL_C: f32 = 120.0;
pub const T_MOTOR_FAULT_C: f32 = 130.0;

// VFD speed limits (Hz) — nominal; actual limits are re-read at startup
// from VFD registers P0-12 (upper limit) / P0-14 (lower limit).
pub const VFD_FREQ_MIN_HZ: f32 = 35.0;
pub const VFD_FREQ_MAX_HZ: f32 = 50.0;
pub const VFD_FREQ_IDLE_HZ: f32 = 35.0;

// Timing (ms)
pub const VFD_ACCEL_MS: u64 = 5500;
pub const UNLOAD_STOP_MS: u64 = 2000;
pub const VFD_DECEL_MS: u64 = 5500;
// Fill-up of the (500 l) tank from empty: fault when the pressure has not
// risen by P_BUILD_PROGRESS_BAR for P_BUILD_TIMEOUT_MS, or is still below
// P_MIN_BUILD_BAR after P_BUILD_MAX_MS. 2026-12-05: a flat 30 s limit to 2 bar
// faulted a healthy start (about 0.7 bar in 30 s).
pub const P_BUILD_TIMEOUT_MS: u64 = 30_000;
pub const P_BUILD_PROGRESS_BAR: f32 = 0.1;
pub const P_BUILD_MAX_MS: u64 = 15 * 60_000;
pub const IDLE_TIMEOUT_MS: u64 = 300_000;
pub const ADC_SAMPLE_MS: u64 = 500;
pub const BUTTON_DEBOUNCE_MS: u64 = 50;

// Rolling 60-minute window, not a fixed clock-hour bucket (a clock-hour
// bucket allows a 2x burst across the boundary). Clearable via HMI.
pub const MAX_STARTS_PER_HOUR: u32 = 25;
pub const STARTS_WINDOW_MS: u64 = 3_600_000;

// Speed-loop PID (Hz output), active during State::Running, holding
// pressure at P_MODULATE_START_BAR. UNCONFIRMED — starting point only,
// needs tuning against the real plant.
pub const PID_KP: f32 = 8.0; // Hz per bar of error
pub const PID_KI: f32 = 0.5; // Hz per bar-second of accumulated error
pub const PID_KD: f32 = 0.0; // disabled — pressure ADC has no filtering yet, D would amplify noise

// NTC — BETA IS UNCONFIRMED. Verify against probe datasheet or measure
// resistance at two known temperatures before trusting shutdown thresholds.
// Piggyback: 100k probe to AGND, 33k 0.1% pull-up from 3V3_A, read by a
// 16-bit ADS1115 that also reads 3V3_A itself, so the conversion is
// ratiometric (no supply constant). 33k puts ~0.5V on the input at the 105°C
// trip, where 16 bits resolve it to well under 0.1 K. The piggyback's
// hardware comparator trips independently at ~110°C (rotor) / ~140°C (motor).
pub const NTC_BETA: f32 = 4000.0;
pub const NTC_REF_OHMS: f32 = 100_000.0; // probe resistance at 25°C
pub const NTC_PULLUP_OHMS: f32 = 33_000.0;
// Refuse to run (TempSensorFault) without a plausible rotor/oil reading.
// Set false only to bench-test with no probe fitted.
pub const TEMP_SENSOR_REQUIRED: bool = true;

// Motor nameplate (WEG W22 7.5kW, 400V delta, 2-pole) — for the HMI's
// nMotorSpeed (rpm from the VFD's running frequency) and nMotorKw. The
// SKI-70's monitor block we know about (see MODBUS_MONITOR_BASE_REG) has
// frequency, current and bus voltage but no output power, so kW is
// ESTIMATED: sqrt(3) * V * I * PF, with V scaled linearly with frequency
// (V/f control). MOTOR_POWER_FACTOR is a typical loaded figure, not
// measured — expect the display to read high at light load.
pub const MOTOR_RATED_HZ: f32 = 50.0;
pub const MOTOR_RATED_RPM: f32 = 2940.0;
pub const MOTOR_RATED_V: f32 = 400.0;
pub const MOTOR_POWER_FACTOR: f32 = 0.85;

// Pressure loop shunt (R2, GPIO0 to GND) — corrected 2026-09-10 to match
// the fabricated board's actual populated value (100Ω per bom.csv);
// previously assumed 165Ω, which was never what got built.
pub const PRESSURE_SHUNT_OHMS: f32 = 100.0;

// Empirical gain correction for the pressure ADC channel, applied to
// raw_voltage in main.rs right after the raw_mv->V unit conversion, ahead
// of everything else (loop_current_ma, pressure_bar). Even with
// AdcCalCurve applied (see main.rs), this chip's ADC still reads ~3.9x
// low on this channel. Espressif's own ESP-IDF docs (adc_calibration.html)
// say per-chip ADC calibration eFuse data is guaranteed burned in at
// manufacturing, which rules out "this chip just lacks calibration data"
// as the explanation — more likely a bug in esp-hal 1.0's eFuse-decode
// path for the C6 specifically (a young release) than missing factory
// data, though the exact mechanism isn't confirmed. Derived 2026-09-10
// from ONE simultaneous comparison against an in-series ammeter (true
// 4.200mA vs 1.080mA implied by the uncorrected reading at the same
// instant) — confirmed as a pure gain error, not an offset, since a
// separate disconnect test already showed true 0V correctly reads back
// as 0V. Single-point gain estimate: reasonable given that, but re-check
// against a second ammeter reading at a different current if this ever
// seems off again.
// 2026-10-29, breadboard build: NOT needed. With the old 4.200/1.080 the
// sensor at atmospheric showed 11.0 bar on the HMI, i.e. a raw ~0.37V —
// the 4mA live zero read correctly. So the ~3.9x was a fault of the old
// PCB's pressure input, not esp-hal's calibration. Re-check with an
// in-series ammeter when calibrating PRESSURE_CAL_* below.
pub const PRESSURE_ADC_GAIN_CORRECTION: f32 = 1.0;

// Two-point linear calibration for sensors::pressure_bar: raw ADC volts
// at 0 bar gauge, and volts per additional bar. Currently just the
// nominal 4-20mA/PRESSURE_SHUNT_OHMS math for a 0-17 bar transducer
// (0.4V = 4mA * 100Ω; 1.6V span over 17 bar = (20-4)mA * 100Ω), so
// behaviour is unchanged until real numbers replace these — take a
// reading at a known bar value against the physical oil-filled gauge
// once the transducer's mounted on the real machine (two readings at
// two different pressures gives V_PER_BAR directly as the slope between
// them; one of those readings can be atmospheric = 0 bar gauge, giving
// V_AT_ZERO_BAR directly, if convenient).
//
// 2026-10-29, breadboard: zero measured — 0.378V steady (32-sample trimmed
// mean) with the sensor open to the room, vs 0.400V nominal. Treated as a
// gain error (shunt tolerance / ADC gain, ~0.945x) rather than an offset, so
// the span is scaled by the same ratio. That's an assumption until a
// second point exists: check against a known pressure (the machine's gauge)
// and replace V_PER_BAR with the measured slope.
//
// 2026-11-04: reset to nominal for the piggyback's ADS1115 and 0.1% shunt;
// the breadboard figure was mostly the C6 ADC's own gain error. Re-measure.
pub const PRESSURE_CAL_V_AT_ZERO_BAR: f32 = 0.400;
pub const PRESSURE_CAL_V_PER_BAR: f32 = 1.6 / 17.0;

// Pins: see Piggyback/pin-allocation.md and src/board/mod.rs. On the
// Waveshare ESP32-S3-Touch-LCD-4 every GPIO is used by the board itself; the
// sensors and valves are on the piggyback, over I2C (GPIO15 SDA / GPIO7 SCL).
// Modbus is UART0 GPIO44 (TX) / GPIO43 (RX) through the onboard SP3485 (Rev 4.0).
// Confirmed 2026-08-30 (had this backwards before): start-assist /
// blow-down-to-intake valve. NOT a pressure-regulation valve — recirculates
// discharge air back to the intake during motor start-up to cut starting
// torque, then closes once the motor's up to speed so real compression can
// begin. See CLAUDE.md "Capacity control strategy". Moved from GPIO26
// (SPI flash). Piggyback PCA9685 channel 0. Polarity: see
// UNLOAD_VALVE_ENERGISE_TO_OPEN below.
// true  = normally-closed valve: GPIO20 high OPENS it (unloads). Powered
//         idle, during the start ramp, stopping and in Fault; unpowered
//         while compressing. Power loss leaves it SHUT (no blow-down).
// false = normally-open valve: GPIO20 high CLOSES it. Unpowered = open =
//         unloaded, the fail-safe arrangement the old notes assumed.
// Normally-OPEN (operator, 2026-10-29 and again 2026-12-05): energised =
// shut, and it must be energised at all times except a manual bUnload and
// about 5 s around start-up. 2026-12-05: it stood open in Idle although
// "on" because VALVE_HOLD_DUTY_PCT = 50 was too weak to hold it (pull-in
// clicked it shut, the drop to the hold duty clicked it open again).
pub const UNLOAD_VALVE_ENERGISE_TO_OPEN: bool = false;
// Waste condensate drain — NOT a load/unload air valve. Manual/timed
// trigger only (see DRAIN_PULSE_MS below), not part of automatic capacity
// control. Piggyback PCA9685 channel 1.
// Confirmed 2026-10-29 by the operator: the drain valve is normally-OPEN,
// so GPIO21 is held HIGH (valve shut) at all times except while bPurge is
// held. Power loss or a reset therefore opens the drain and vents the tank
// through it until the firmware is back up.
pub const DRAIN_VALVE_ENERGISE_TO_OPEN: bool = false;
// Modbus baud must match the SKI-70's Pd-00 (=5, 9600).
pub const MODBUS_BAUD_RATE: u32 = 9600;

// Modbus (SKI-70). Verified on the drive 2026-12-05 over USB-RS485: wire
// addresses equal the SKI780 protocol doc's hex addresses, with no +1 shift.
pub const MODBUS_SLAVE_ADDR: u8 = 1;
pub const MODBUS_CONTROL_WORD_REG: u16 = 0x2000; // 1 = run forward, 5 = free stop, 6 = decel stop
pub const MODBUS_FREQ_SETPOINT_REG: u16 = 0x1000; // % of max freq * 100, i.e. Hz * 200 at P0-10 = 50 Hz
// 5 registers from U0-00: running freq/100, set freq/100, bus voltage/10,
// output voltage, output current (0.01 A assumed; unit not confirmed).
pub const MODBUS_MONITOR_BASE_REG: u16 = 0x7000;
// P0-10 (maximum frequency), P0-12 (upper limit), P0-14 (lower limit), in
// 0.01 Hz, read as one 5-register block (P0-11 and P0-13 are in between).
pub const MODBUS_FREQ_PARAMS_BASE_REG: u16 = 0xF00A;
pub const MODBUS_MAX_REGS_PER_READ: u8 = 5; // what we ask for; the SKI780 doc allows 12

// VFD request schedule (spec: docs/modbus-spec.md, section 6). `vfd.rs` is
// the only code that talks to the drive and the only reader of these. The SKI-70's RS485 went silent for minutes at a
// time under sustained polling at 1 request/s or faster; 1 request per 2 s
// ran clean for 9+ minutes, so that is the ceiling for routine traffic.
// Replies take ~20 ms, so the timeout is generous.
pub const VFD_RESPONSE_TIMEOUT_MS: u64 = 300;
// Minimum spacing before a start/stop command or the frequency write that
// starts a run (rare, and a stop must not wait long).
pub const VFD_CMD_GAP_MS: u64 = 250;
// Minimum spacing before routine traffic: monitor, parameter reads and the
// running-speed updates.
pub const VFD_POLL_GAP_MS: u64 = 2000;
pub const VFD_MONITOR_MS: u64 = 2000;
// Running-speed update interval, and the smallest change worth sending.
pub const VFD_FREQ_WRITE_MS: u64 = 4000;
pub const VFD_FREQ_DEADBAND_HZ: f32 = 0.1;
// A failed exchange is retried this many extra times, VFD_RETRY_BACKOFF_MS
// apart; after that it keeps trying at VFD_POLL_GAP_MS.
pub const VFD_RETRIES: u32 = 2;
pub const VFD_RETRY_BACKOFF_MS: u64 = 500;
// No good reply for this long = comms lost (a single dropped frame is not).
pub const VFD_COMMS_LOST_MS: u64 = 8000;

// VFD-side params confirmed set (2026-08-30): P0-02=2 (comms cmd source),
// P0-03=9 (comms freq source), Pd-00=5 (9600 baud), Pd-01=3 (8N1),
// Pd-02=1 (slave addr 1). Pd-params may reset on power-cycle — these are
// NOT re-written by firmware (chicken-and-egg over the same bus); if comms
// fail after a power outage, reverify these on the VFD's own keypad first.

// Hold-to-act HMI buttons (bPurge -> drain, bUnload -> start-assist valve
// forced open). Each valve follows press/release, but auto-releases after
// this long: a release event lost to a display glitch or reboot mid-press
// must not leave the drain blowing or the compressor unloaded forever.
pub const DRAIN_MAX_HOLD_MS: u64 = 30_000;
pub const UNLOAD_MAX_HOLD_MS: u64 = 30_000;

// Solenoid PWM hold (valve.rs): full drive for VALVE_PULL_IN_MS, then
// VALVE_HOLD_DUTY_PCT. 1kHz, not an inaudible 20kHz: the breadboard's
// flyback diodes are 1N400x, whose slow reverse recovery is fine at 1kHz
// but not at 20kHz (see valve.rs). The coil may hum faintly while holding.
// Tune the hold duty on the real valves: lower it until a valve drops out
// (or leaks) when held, then set it ~15 points above that. 50% is a safe
// start for most valve coils.
pub const VALVE_PWM_HZ: u32 = 1_000;
// 500, not 200: on the bench the start-assist valve sometimes hadn't fully
// seated after 200ms and then couldn't finish pulling in at hold duty.
pub const VALVE_PULL_IN_MS: u64 = 500;
// 100, not 50: at 50% the machine's valves dropped out half a second after
// pull-in (2026-12-05). Both coils are therefore on continuously (~14 W
// each); lower it only after testing against tank pressure.
pub const VALVE_HOLD_DUTY_PCT: u8 = 100;
// The coil wrecks the analog readings on the breadboard: PWM switching put
// the NTC at 100-135°C (for 25°C), and its current through the shared
// ground pulls pressure 0.3-1.7 bar low. So holding valves are switched
// off for each ADC sample burst — see PwmValve::quiet — after letting the
// sensor RC filters (≤1ms) settle for this long.
// 12, not the RC filters' ~1ms: measured on the breadboard, the pressure
// input is still settling 5ms after switch-off and flat from ~9ms. The
// valve doesn't notice: its freewheeling current barely decays in 20ms.
pub const VALVE_QUIET_SETTLE_MS: u64 = 12;

// A sensor fault, over-pressure or over-temperature must persist for this
// many consecutive control ticks (ADC_SAMPLE_MS each, so 1.5s) before it
// latches a fault — one glitched reading (a solenoid switching, a loose
// contact) mustn't stop the machine. Pressure and oil temperature can't
// physically move far in 1.5s on this machine.
pub const FAULT_CONFIRM_TICKS: u8 = 3;

// Nextion component ids are no longer configured here: the link task asks
// the display for each button's id by name (`get bUnload.id`) every time it
// (re)connects, so re-ordering components in the Editor can't break input.

/// Waveshare mounts the 4" panel upside down relative to its scan order and
/// rotates 180 deg in software (V4 demo); touch comes in the panel's frame,
/// so it is rotated with it. Flip this if the picture is upside down.
pub const DISPLAY_ROTATE_180: bool = true;

/// Backlight brightness through the CH32 expander's PWM, 0-100 %.
pub const BACKLIGHT_PCT: u8 = 100;

// Audible alerts (docs/alerts.md). The beeper sounds for errors only.
// Times in ms. A warning must be present this long before it beeps.
pub const ALARM_WARNING_DEBOUNCE_MS: u64 = 10_000;
// SAFE is low until the firmware's heartbeat has run for a moment, so an open
// interlock is ignored this long after boot.
pub const ALARM_BOOT_GRACE_MS: u64 = 10_000;
// TRIP: 4 fast beeps every 5 s for 2 min, then every 30 s.
pub const ALARM_TRIP_FAST_MS: u64 = 5_000;
pub const ALARM_TRIP_FAST_FOR_MS: u64 = 120_000;
pub const ALARM_TRIP_SLOW_MS: u64 = 30_000;
// FAULT: 2 long beeps every 30 s for 10 min, then every 5 min.
pub const ALARM_FAULT_FAST_MS: u64 = 30_000;
pub const ALARM_FAULT_FAST_FOR_MS: u64 = 600_000;
pub const ALARM_FAULT_SLOW_MS: u64 = 300_000;
// WARNING: 1 short beep, again every 10 min while it lasts.
pub const ALARM_WARNING_REPEAT_MS: u64 = 600_000;
