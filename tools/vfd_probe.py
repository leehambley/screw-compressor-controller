#!/usr/bin/env python3
"""Read-only Modbus RTU probe for the SAKO SKI-70 VFD over a USB-RS485 adapter.

  pip install pyserial
  python vfd_probe.py COM5              # read monitor + freq limits
  python vfd_probe.py COM5 --scan       # try baud / format / address combos
  python vfd_probe.py COM5 --raw        # dump raw bytes (shows echo / noise)

Never writes to the drive.
"""
import argparse
import itertools
import struct
import sys
import time

import serial

RTS_MODE = None
MONITOR_REG = 0x7000  # U0-00 run freq/100, U0-01 set freq/100, U0-02 bus V/10, U0-03 out V, U0-04 out I
LIMITS_REG = 0xF00C   # P0-12 upper, P0-13, P0-14 lower, in 0.01 Hz

FORMATS = {
    "8N1": (serial.EIGHTBITS, serial.PARITY_NONE, serial.STOPBITS_ONE),
    "8E1": (serial.EIGHTBITS, serial.PARITY_EVEN, serial.STOPBITS_ONE),
    "8O1": (serial.EIGHTBITS, serial.PARITY_ODD, serial.STOPBITS_ONE),
    "8N2": (serial.EIGHTBITS, serial.PARITY_NONE, serial.STOPBITS_TWO),
}


def crc16(data: bytes) -> int:
    crc = 0xFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0xA001 if crc & 1 else crc >> 1
    return crc


def read_regs(ser, addr, reg, count, raw=False):
    """Returns list of register values, or a string describing the failure."""
    req = struct.pack(">BBHH", addr, 0x03, reg, count)
    req += struct.pack("<H", crc16(req))
    expected = 5 + 2 * count

    ser.reset_input_buffer()
    time.sleep(0.02)
    if RTS_MODE:  # manual DE/RE control: RTS=tx level while sending, opposite after
        ser.rts = RTS_MODE == "high"
        time.sleep(0.002)
    ser.write(req)
    ser.flush()
    time.sleep(11 / ser.baudrate * 1.5)
    if RTS_MODE:
        ser.rts = RTS_MODE != "high"
    rx = ser.read(expected + len(req))  # allow for a possible echo of our request
    if raw:
        print(f"    tx: {req.hex(' ')}")
        print(f"    rx: {rx.hex(' ') if rx else '(nothing)'}")

    if not rx:
        return "no reply (timeout)"
    if rx.startswith(req) and len(rx) > len(req):  # adapter echoes TX
        rx = rx[len(req):]
    if len(rx) < 5:
        return f"short frame: {rx.hex(' ')}"
    if rx[1] & 0x80:
        return f"exception response, code 0x{rx[2]:02X}: {rx.hex(' ')}"
    if len(rx) < expected:
        return f"short frame ({len(rx)}/{expected} bytes): {rx.hex(' ')}"
    rx = rx[:expected]
    if struct.unpack("<H", rx[-2:])[0] != crc16(rx[:-2]):
        return f"bad CRC: {rx.hex(' ')}"
    if rx[0] != addr or rx[1] != 0x03 or rx[2] != 2 * count:
        return f"unexpected header: {rx.hex(' ')}"
    return list(struct.unpack(f">{count}H", rx[3:3 + 2 * count]))


def open_port(port, baud, fmt):
    bits, parity, stop = FORMATS[fmt]
    return serial.Serial(port, baud, bytesize=bits, parity=parity,
                         stopbits=stop, timeout=0.3)


def probe(args):
    with open_port(args.port, args.baud, args.format) as ser:
        print(f"{args.port} {args.baud} {args.format} addr {args.addr}")
        if args.settle:  # opening some USB-serial ports resets the board (boot log on the line)
            time.sleep(args.settle)
            ser.reset_input_buffer()
        r = read_regs(ser, args.addr, MONITOR_REG, 5, args.raw)
        if isinstance(r, str):
            print(f"  monitor (0x{MONITOR_REG:04X}): FAIL - {r}")
        else:
            print(f"  monitor (0x{MONITOR_REG:04X}): running {r[0] / 100:.2f} Hz, set {r[1] / 100:.2f} Hz, "
                  f"bus {r[2] / 10:.1f} V, out {r[3]} V, I raw {r[4]}")
        r = read_regs(ser, args.addr, LIMITS_REG, 3, args.raw)
        if isinstance(r, str):
            print(f"  limits  (0x{LIMITS_REG:04X}): FAIL - {r}")
        else:
            print(f"  limits  (0x{LIMITS_REG:04X}): upper {r[0] / 100:.2f} Hz, "
                  f"lower {r[2] / 100:.2f} Hz")


def scan(args):
    print("Scanning (read-only)... the drive's Pd-00/01/02 must match one of these.")
    found = False
    for baud, fmt, addr in itertools.product(
            (9600, 19200, 4800, 38400, 2400, 115200), FORMATS, range(1, 4)):
        with open_port(args.port, baud, fmt) as ser:
            r = read_regs(ser, addr, MONITOR_REG, 3)
        if not isinstance(r, str):
            print(f"  RESPONSE at {baud} {fmt} addr {addr}: {r}")
            found = True
        elif not r.startswith("no reply"):
            print(f"  partial at {baud} {fmt} addr {addr}: {r}")
    if not found:
        print("  no valid response on any combination")


def sniff(args):
    """Passive listener: print every frame seen on the bus (never transmits)."""
    gap = 4 * 11 / args.baud  # a bit over 3.5 character times
    t0 = time.time()
    print(f"Listening {args.sniff:.0f}s on {args.port} {args.baud} {args.format} (passive)")
    with open_port(args.port, args.baud, args.format) as ser:
        ser.timeout = 0.002
        buf, last = b"", None
        while time.time() - t0 < args.sniff:
            chunk = ser.read(64)
            now = time.time()
            if chunk:
                buf += chunk
                last = now
            elif buf and last is not None and now - last > gap:
                ok = len(buf) >= 4 and struct.unpack("<H", buf[-2:])[0] == crc16(buf[:-2])
                print(f"  t={now - t0:6.2f}s  {len(buf):2d} bytes  crc {'ok ' if ok else 'BAD'}  {buf.hex(' ')}")
                buf, last = b"", None
    print("done")


def main():
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("port", help="serial port, e.g. COM5")
    p.add_argument("--baud", type=int, default=9600)
    p.add_argument("--format", choices=FORMATS, default="8N1")
    p.add_argument("--addr", type=int, default=1)
    p.add_argument("--scan", action="store_true")
    p.add_argument("--raw", action="store_true", help="print raw tx/rx bytes")
    p.add_argument("--settle", type=float, default=0.0, metavar="SECONDS",
                   help="wait after opening the port, e.g. 2 when going through an ESP32 bridge")
    p.add_argument("--sniff", type=float, metavar="SECONDS",
                   help="listen only, print every frame on the bus (adapter in parallel with another master)")
    p.add_argument("--rts", choices=("high", "low"),
                   help="drive RTS as the transmit-enable line (for adapters without auto-direction)")
    args = p.parse_args()
    global RTS_MODE
    RTS_MODE = args.rts
    try:
        if args.sniff:
            sniff(args)
        else:
            scan(args) if args.scan else probe(args)
    except serial.SerialException as e:
        sys.exit(f"serial error: {e}")


if __name__ == "__main__":
    main()
