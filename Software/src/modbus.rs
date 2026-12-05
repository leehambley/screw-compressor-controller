//! Modbus RTU master for the SAKO SKI-70 through the Waveshare's onboard
//! SP3485 (UART0, RC auto-direction). Framing, CRC and exactly one
//! request/response exchange at a time. It knows nothing about *when* to
//! talk: `vfd.rs` is the only caller and owns the schedule.
//!
//! The spec is docs/modbus-spec.md; the register map was verified on the
//! drive 2026-12-05.

use embassy_time::{Duration, Instant, Timer};
use esp_hal::Async;
use esp_hal::uart::Uart;

use crate::config;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModbusError {
    /// No complete reply within the response timeout.
    Timeout,
    /// UART write failed.
    Io,
    /// CRC16 mismatch.
    BadCrc,
    /// The drive answered with a Modbus exception (code attached).
    Exception(u8),
    /// A reply that isn't an answer to our request (wrong address, function
    /// or length).
    UnexpectedResponse,
}

/// Run/stop commands, written to `MODBUS_CONTROL_WORD_REG`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    Run,
    StopDecel,
    StopCoast,
}

impl Command {
    fn code(self) -> u16 {
        match self {
            Command::Run => 1,
            Command::StopCoast => 5,
            Command::StopDecel => 6,
        }
    }
}

/// U0-00..U0-04.
#[derive(Debug, Clone, Copy)]
pub struct Monitor {
    pub running_hz: f32,
    pub set_hz: f32,
    pub bus_v: f32,
    pub out_v: f32,
    pub amps: f32,
}

/// P0-10 (maximum frequency), P0-12 (upper limit), P0-14 (lower limit).
#[derive(Debug, Clone, Copy)]
pub struct FreqParams {
    pub max_hz: f32,
    pub upper_hz: f32,
    pub lower_hz: f32,
}

const MAX_REGS: usize = config::MODBUS_MAX_REGS_PER_READ as usize;
const MAX_FRAME: usize = 5 + 2 * MAX_REGS;

pub struct SkiVfd<'d> {
    uart: Uart<'d, Async>,
    byte_time: Duration,
    last_activity: Instant,
}

impl<'d> SkiVfd<'d> {
    pub fn new(uart: Uart<'d, Async>) -> Self {
        // One character: start + 8 data + stop = 11 bits.
        let byte_us = 11 * 1_000_000 / config::MODBUS_BAUD_RATE as u64;
        Self {
            uart,
            byte_time: Duration::from_micros(byte_us),
            last_activity: Instant::now(),
        }
    }

    /// Time since the last exchange with the drive finished (success or not).
    pub fn idle_for(&self) -> Duration {
        Instant::now() - self.last_activity
    }

    pub async fn command(&mut self, command: Command) -> Result<(), ModbusError> {
        self.write_register(config::MODBUS_CONTROL_WORD_REG, command.code())
            .await
    }

    /// The setpoint is a percentage of the drive's maximum frequency (P0-10),
    /// in hundredths of a percent.
    pub async fn set_frequency(&mut self, hz: f32, max_hz: f32) -> Result<(), ModbusError> {
        let fraction = if max_hz > 0.0 {
            (hz / max_hz).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let value = (fraction * 10_000.0 + 0.5) as u16;
        self.write_register(config::MODBUS_FREQ_SETPOINT_REG, value)
            .await
    }

    pub async fn read_monitor(&mut self) -> Result<Monitor, ModbusError> {
        let mut r = [0u16; 5];
        self.read_registers(config::MODBUS_MONITOR_BASE_REG, &mut r)
            .await?;
        Ok(Monitor {
            running_hz: r[0] as f32 / 100.0,
            set_hz: r[1] as f32 / 100.0,
            bus_v: r[2] as f32 / 10.0,
            out_v: r[3] as f32,
            amps: r[4] as f32 / 100.0,
        })
    }

    pub async fn read_freq_params(&mut self) -> Result<FreqParams, ModbusError> {
        let mut r = [0u16; 5]; // P0-10 .. P0-14
        self.read_registers(config::MODBUS_FREQ_PARAMS_BASE_REG, &mut r)
            .await?;
        Ok(FreqParams {
            max_hz: r[0] as f32 / 100.0,
            upper_hz: r[2] as f32 / 100.0,
            lower_hz: r[4] as f32 / 100.0,
        })
    }

    async fn write_register(&mut self, reg: u16, value: u16) -> Result<(), ModbusError> {
        let mut req = [0u8; 8];
        req[0] = config::MODBUS_SLAVE_ADDR;
        req[1] = 0x06;
        req[2..4].copy_from_slice(&reg.to_be_bytes());
        req[4..6].copy_from_slice(&value.to_be_bytes());
        let crc = crc16(&req[..6]);
        req[6..8].copy_from_slice(&crc.to_le_bytes());

        let mut resp = [0u8; MAX_FRAME];
        let n = self.exchange(&req, &mut resp).await?;
        if n != 8 || resp[..6] != req[..6] {
            return Err(ModbusError::UnexpectedResponse);
        }
        Ok(())
    }

    async fn read_registers(&mut self, start: u16, out: &mut [u16]) -> Result<(), ModbusError> {
        assert!(out.len() <= MAX_REGS);
        let mut req = [0u8; 8];
        req[0] = config::MODBUS_SLAVE_ADDR;
        req[1] = 0x03;
        req[2..4].copy_from_slice(&start.to_be_bytes());
        req[4..6].copy_from_slice(&(out.len() as u16).to_be_bytes());
        let crc = crc16(&req[..6]);
        req[6..8].copy_from_slice(&crc.to_le_bytes());

        let mut resp = [0u8; MAX_FRAME];
        let n = self.exchange(&req, &mut resp).await?;
        if n != 5 + 2 * out.len() || resp[2] as usize != 2 * out.len() {
            return Err(ModbusError::UnexpectedResponse);
        }
        for (i, reg) in out.iter_mut().enumerate() {
            *reg = u16::from_be_bytes([resp[3 + 2 * i], resp[4 + 2 * i]]);
        }
        Ok(())
    }

    /// One request and its reply. Returns the reply length; the reply is
    /// validated (address, function, CRC) and exceptions become errors.
    async fn exchange(
        &mut self,
        req: &[u8; 8],
        resp: &mut [u8; MAX_FRAME],
    ) -> Result<usize, ModbusError> {
        let result = self.exchange_inner(req, resp).await;
        self.last_activity = Instant::now();
        result
    }

    async fn exchange_inner(
        &mut self,
        req: &[u8; 8],
        resp: &mut [u8; MAX_FRAME],
    ) -> Result<usize, ModbusError> {
        // Anything still in the FIFO is a late reply to something earlier.
        self.discard_rx();

        let mut sent = 0;
        while sent < req.len() {
            sent += self
                .uart
                .write(&req[sent..])
                .map_err(|_| ModbusError::Io)?;
        }
        self.uart.flush().map_err(|_| ModbusError::Io)?;
        // An auto-direction transceiver can hand our own bytes (or a glitch as
        // its driver switches off) back on RO. The drive waits at least 3.5
        // characters plus Pd-03 before answering, so after one character time
        // whatever is in the FIFO is ours, not the reply.
        Timer::after(self.byte_time).await;
        self.discard_rx();

        let deadline = Instant::now() + Duration::from_millis(config::VFD_RESPONSE_TIMEOUT_MS);
        let mut have = 0;
        // Address, function, and byte count (or exception code).
        self.fill(resp, &mut have, 3, deadline).await?;
        if resp[0] != req[0] {
            return Err(ModbusError::UnexpectedResponse);
        }
        let total = if resp[1] == req[1] | 0x80 {
            5
        } else if resp[1] == req[1] {
            match req[1] {
                0x03 => 3 + resp[2] as usize + 2,
                0x06 => 8,
                _ => return Err(ModbusError::UnexpectedResponse),
            }
        } else {
            return Err(ModbusError::UnexpectedResponse);
        };
        if total > MAX_FRAME {
            return Err(ModbusError::UnexpectedResponse);
        }
        self.fill(resp, &mut have, total, deadline).await?;

        let crc = u16::from_le_bytes([resp[total - 2], resp[total - 1]]);
        if crc16(&resp[..total - 2]) != crc {
            return Err(ModbusError::BadCrc);
        }
        if resp[1] & 0x80 != 0 {
            return Err(ModbusError::Exception(resp[2]));
        }
        Ok(total)
    }

    /// Reads until `buf[..want]` is full or the deadline passes.
    async fn fill(
        &mut self,
        buf: &mut [u8; MAX_FRAME],
        have: &mut usize,
        want: usize,
        deadline: Instant,
    ) -> Result<(), ModbusError> {
        while *have < want {
            if Instant::now() >= deadline {
                log::debug!("modbus: timeout with {} of {} bytes {:02x?}", have, want, &buf[..*have]);
                return Err(ModbusError::Timeout);
            }
            // `read_buffered` reports (and clears) a latched framing or
            // overflow error instead of reading, so an Err means "try again".
            if let Ok(n) = self.uart.read_buffered(&mut buf[*have..want]) {
                *have += n;
            }
            if *have < want {
                Timer::after(Duration::from_millis(1)).await;
            }
        }
        Ok(())
    }

    /// Empties the RX FIFO without waiting. Bounded, because a latched error
    /// makes `read_buffered` return Err once before it reads again.
    fn discard_rx(&mut self) {
        let mut junk = [0u8; 32];
        for _ in 0..8 {
            if let Ok(0) = self.uart.read_buffered(&mut junk) {
                return;
            }
        }
    }
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        crc ^= byte as u16;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}
