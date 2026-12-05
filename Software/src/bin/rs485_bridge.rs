//! Diagnostic-only: transparent USB-Serial-JTAG <-> RS485 bridge through the
//! Waveshare's onboard SP3485 (UART0, TX GPIO44 -> DI, RX GPIO43 <- RO), 9600 8N1.
//! Lets a PC speak Modbus to the VFD through the ESP's own transceiver, e.g.
//!   python tools/vfd_probe.py COM9 --raw
//! Nothing is logged: any extra byte on the USB port would corrupt the stream.
//!
//! Flash with `cargo run --release --bin rs485-bridge` (or espflash flash),
//! then reflash `compressor-controller` when done.

#![no_std]
#![no_main]

use esp_backtrace as _;
use esp_hal::uart::{Config as UartConfig, Uart};
use esp_hal::usb_serial_jtag::UsbSerialJtag;

esp_bootloader_esp_idf::esp_app_desc!();

const BAUD: u32 = 9600;

#[esp_hal::main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());

    let mut uart = Uart::new(peripherals.UART0, UartConfig::default().with_baudrate(BAUD))
        .unwrap()
        .with_tx(peripherals.GPIO44)
        .with_rx(peripherals.GPIO43);
    let mut usb = UsbSerialJtag::new(peripherals.USB_DEVICE);

    let mut buf = [0u8; 128];
    loop {
        // USB -> RS485: take whatever has arrived and send it as one burst.
        let mut n = 0;
        while n < buf.len() {
            match usb.read_byte() {
                Ok(b) => {
                    buf[n] = b;
                    n += 1;
                }
                Err(_) => break,
            }
        }
        if n > 0 {
            let mut sent = 0;
            while sent < n {
                sent += uart.write(&buf[sent..n]).unwrap_or(0);
            }
            let _ = uart.flush();
        }

        // RS485 -> USB
        let m = uart.read_buffered(&mut buf).unwrap_or(0);
        if m > 0 {
            let _ = usb.write(&buf[..m]);
        }
    }
}
