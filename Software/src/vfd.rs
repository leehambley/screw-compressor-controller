//! The only code that talks to the SKI-70. Spec: docs/modbus-spec.md (keep
//! the two in step).
//!
//! One task owns the UART and the Modbus driver; nothing else can reach it.
//! The rest of the firmware states what it *wants* (`run`, `set_target_hz`,
//! `stop`: cheap, non-blocking, safe to call every tick) and reads a snapshot
//! (`status`). The task turns that into requests on one schedule, one
//! exchange at a time:
//!
//! 1. a stop the drive hasn't acknowledged
//! 2. the drive's parameters (needed to scale the speed) when a run is wanted
//! 3. the speed setpoint, then the run command, to start
//! 4. a routine speed update while running
//! 5. housekeeping: parameters until known, then the monitor
//!
//! Spacing is enforced from the end of the previous exchange: short for
//! commands (`VFD_CMD_GAP_MS`), long for routine traffic (`VFD_POLL_GAP_MS`).
//! A failed exchange is retried after a backoff, and several in a row mean
//! "state unknown": the stop gets re-sent and a run gets re-established.

use core::cell::Cell;

use embassy_futures::select::select;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};

use crate::config;
use crate::modbus::{Command, ModbusError, SkiVfd};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StopKind {
    /// Ramp down over the drive's deceleration time.
    Decel,
    /// Cut the output and coast (faults).
    Coast,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Want {
    Stop(StopKind),
    Run,
}

#[derive(Debug, Clone, Copy)]
struct Desired {
    want: Want,
    hz: f32,
}

/// What the drive has been told (and acknowledged), as far as we know.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sent {
    Unknown,
    Run,
    Stopped(StopKind),
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Stop(StopKind),
    Params,
    Freq(f32),
    Run,
    Monitor,
}

/// Snapshot for the rest of the firmware.
#[derive(Debug, Clone, Copy)]
pub struct Status {
    /// When the drive last gave a good reply to anything.
    pub last_ok: Option<Instant>,
    pub running_hz: Option<f32>,
    pub amps: Option<f32>,
    pub bus_v: Option<f32>,
    /// The drive's own (lower, upper) frequency limits.
    pub limits: Option<(f32, f32)>,
}

impl Status {
    const NONE: Status = Status {
        last_ok: None,
        running_hz: None,
        amps: None,
        bus_v: None,
        limits: None,
    };

    /// The drive answered recently enough to trust it.
    pub fn comms_ok(&self) -> bool {
        self.last_ok.is_some_and(|t| {
            Instant::now()
                .checked_duration_since(t)
                .is_none_or(|d| d.as_millis() < config::VFD_COMMS_LOST_MS)
        })
    }
}

static DESIRED: Mutex<CriticalSectionRawMutex, Cell<Desired>> = Mutex::new(Cell::new(Desired {
    want: Want::Stop(StopKind::Coast),
    hz: 0.0,
}));
static STATUS: Mutex<CriticalSectionRawMutex, Cell<Status>> = Mutex::new(Cell::new(Status::NONE));
static WAKE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

fn want_changed(f: impl FnOnce(&mut Desired)) {
    let changed = DESIRED.lock(|c| {
        let before = c.get();
        let mut after = before;
        f(&mut after);
        c.set(after);
        before.want != after.want
    });
    if changed {
        WAKE.signal(());
    }
}

/// Run at `hz`. Idempotent.
pub fn run(hz: f32) {
    want_changed(|d| {
        d.want = Want::Run;
        d.hz = hz;
    });
}

/// Change the speed target while running. Sent at a throttled rate.
pub fn set_target_hz(hz: f32) {
    want_changed(|d| d.hz = hz);
}

/// Stop. Idempotent: call it every tick if that is convenient.
pub fn stop(kind: StopKind) {
    want_changed(|d| d.want = Want::Stop(kind));
}

pub fn status() -> Status {
    STATUS.lock(|c| c.get())
}

fn update_status(f: impl FnOnce(&mut Status)) {
    STATUS.lock(|c| {
        let mut s = c.get();
        f(&mut s);
        c.set(s);
    });
}

fn stop_satisfied(sent: Sent, kind: StopKind) -> bool {
    match sent {
        Sent::Stopped(k) => k == kind || (k == StopKind::Coast && kind == StopKind::Decel),
        _ => false,
    }
}

#[embassy_executor::task]
pub async fn task(mut vfd: SkiVfd<'static>) {
    let mut sent = Sent::Unknown;
    let mut max_hz: Option<f32> = None;
    let mut last_hz: Option<f32> = None;
    let mut last_freq_at: Option<Instant> = None;
    let mut last_monitor_at: Option<Instant> = None;
    // Earliest time to try again after a failure.
    let mut retry_at: Option<Instant> = None;
    let mut fails: u32 = 0;

    loop {
        let now = Instant::now();
        let d = DESIRED.lock(|c| c.get());
        let retry = retry_at.unwrap_or(now);
        let cmd_gap = config::VFD_CMD_GAP_MS;
        let poll_gap = config::VFD_POLL_GAP_MS;

        // What to do next, when it is due, and how long the bus must have
        // been quiet first.
        let (op, due, gap_ms) = match d.want {
            Want::Stop(k) if !stop_satisfied(sent, k) => (Op::Stop(k), retry, cmd_gap),
            Want::Run if max_hz.is_none() => (Op::Params, retry, cmd_gap),
            Want::Run if sent != Sent::Run => {
                if last_hz.is_none_or(|h| (h - d.hz).abs() >= config::VFD_FREQ_DEADBAND_HZ) {
                    (Op::Freq(d.hz), retry, cmd_gap)
                } else {
                    (Op::Run, retry, cmd_gap)
                }
            }
            _ if max_hz.is_none() => (Op::Params, retry, poll_gap),
            _ => {
                // Routine traffic: whichever of the monitor read and a speed
                // update is due first.
                let monitor_at = last_monitor_at
                    .map(|t| t + Duration::from_millis(config::VFD_MONITOR_MS))
                    .unwrap_or(now)
                    .max(retry);
                let speed_update = d.want == Want::Run
                    && last_hz.is_none_or(|h| (h - d.hz).abs() >= config::VFD_FREQ_DEADBAND_HZ);
                if speed_update {
                    let freq_at = last_freq_at
                        .map(|t| t + Duration::from_millis(config::VFD_FREQ_WRITE_MS))
                        .unwrap_or(now)
                        .max(retry);
                    if freq_at <= monitor_at {
                        (Op::Freq(d.hz), freq_at, poll_gap)
                    } else {
                        (Op::Monitor, monitor_at, poll_gap)
                    }
                } else {
                    (Op::Monitor, monitor_at, poll_gap)
                }
            }
        };

        let idle = vfd.idle_for();
        let gap = Duration::from_millis(gap_ms);
        let quiet_at = if idle < gap { now + (gap - idle) } else { now };
        let go_at = due.max(quiet_at);
        if go_at > now {
            // A new want (above all a stop) wakes us to re-plan.
            select(Timer::at(go_at), WAKE.wait()).await;
            continue;
        }

        let result: Result<(), ModbusError> = match op {
            Op::Stop(k) => vfd
                .command(match k {
                    StopKind::Decel => Command::StopDecel,
                    StopKind::Coast => Command::StopCoast,
                })
                .await,
            Op::Run => vfd.command(Command::Run).await,
            Op::Freq(hz) => {
                vfd.set_frequency(hz, max_hz.unwrap_or(config::VFD_FREQ_MAX_HZ))
                    .await
            }
            Op::Params => match vfd.read_freq_params().await {
                Ok(p) => {
                    max_hz = Some(p.max_hz);
                    update_status(|s| s.limits = Some((p.lower_hz, p.upper_hz)));
                    log::info!(
                        "vfd: max {} Hz, limits {}..{} Hz",
                        p.max_hz,
                        p.lower_hz,
                        p.upper_hz
                    );
                    Ok(())
                }
                Err(e) => Err(e),
            },
            Op::Monitor => match vfd.read_monitor().await {
                Ok(m) => {
                    update_status(|s| {
                        s.running_hz = Some(m.running_hz);
                        s.amps = Some(m.amps);
                        s.bus_v = Some(m.bus_v);
                    });
                    last_monitor_at = Some(Instant::now());
                    Ok(())
                }
                Err(e) => Err(e),
            },
        };

        match result {
            Ok(()) => {
                if fails > config::VFD_RETRIES {
                    log::info!("vfd: comms back after {fails} failed exchanges");
                }
                fails = 0;
                retry_at = None;
                let t = Instant::now();
                update_status(|s| s.last_ok = Some(t));
                match op {
                    Op::Stop(k) => sent = Sent::Stopped(k),
                    Op::Run => sent = Sent::Run,
                    Op::Freq(hz) => {
                        last_hz = Some(hz);
                        last_freq_at = Some(t);
                    }
                    Op::Params | Op::Monitor => {}
                }
            }
            Err(e) => {
                fails += 1;
                let backoff = if fails <= config::VFD_RETRIES {
                    config::VFD_RETRY_BACKOFF_MS
                } else {
                    config::VFD_POLL_GAP_MS
                };
                retry_at = Some(Instant::now() + Duration::from_millis(backoff));
                if fails == config::VFD_RETRIES + 1 {
                    // Retries used up: don't assume anything about the drive.
                    sent = Sent::Unknown;
                    last_hz = None;
                    log::warn!("vfd: {op:?} failed: {e:?}, drive state unknown");
                } else if fails > config::VFD_RETRIES && fails % 20 == 0 {
                    log::warn!("vfd: still no reply ({fails} failed exchanges): {e:?}");
                } else {
                    log::debug!("vfd: {op:?} failed: {e:?} ({fails})");
                }
            }
        }
    }
}
