//! Diagnostic-only, read-only: tests whether the SKI-70 recovers when left
//! alone. Stays completely silent on the bus for QUIET_S seconds, then sends
//! one monitor read every PERIOD_S seconds and logs whether it answered.
//! Never writes to the drive.

#![no_std]
#![no_main]

use esp_backtrace as _;
use esp_hal::time::{Duration, Instant};
use esp_hal::uart::{Config as UartConfig, Uart};

esp_bootloader_esp_idf::esp_app_desc!();

const QUIET_S: u64 = 120;
const PERIOD_S: u64 = 30;

// 01 03 70 00 00 05 + CRC (monitor, 5 regs)
const MON: [u8; 8] = [0x01, 0x03, 0x70, 0x00, 0x00, 0x05, 0x9f, 0x09];

fn wait_s(s: u64) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(s) {}
}

#[esp_hal::main]
fn main() -> ! {
    esp_println::logger::init_logger_from_env();
    let peripherals = esp_hal::init(esp_hal::Config::default());

    let mut uart = Uart::new(peripherals.UART0, UartConfig::default().with_baudrate(9600))
        .unwrap()
        .with_tx(peripherals.GPIO44)
        .with_rx(peripherals.GPIO43);
    let boot = Instant::now();
    let mut buf = [0u8; 64];
    log::info!("quiet-test: silent on the bus for {QUIET_S}s, then 1 request per {PERIOD_S}s");

    let mut left = QUIET_S;
    while left > 0 {
        wait_s(10);
        left = left.saturating_sub(10);
        log::info!("quiet-test: t={}s still silent", boot.elapsed().as_secs());
    }

    loop {
        while uart.read_buffered(&mut buf).unwrap_or(0) > 0 {}
        let mut sent = 0;
        while sent < MON.len() {
            sent += uart.write(&MON[sent..]).unwrap_or(0);
        }
        let _ = uart.flush();

        let t = Instant::now();
        let mut got = 0;
        while t.elapsed() < Duration::from_millis(300) && got < 15 {
            if let Ok(n) = uart.read_buffered(&mut buf[got..15]) {
                got += n;
            }
        }
        log::info!(
            "quiet-test: t={}s single request -> rx {} {}",
            boot.elapsed().as_secs(),
            got,
            if got == 15 { "OK" } else { "NO REPLY" }
        );
        wait_s(PERIOD_S);
    }
}
