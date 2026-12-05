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
MONITOR_REG = 28673  # freq/100, current/100, bus voltage/10
LIMITS_REG = 61453   # P0-12 min, (unused), P0-14 max, in Hz*200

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
        r = read_regs(ser, args.addr, MONITOR_REG, 3, args.raw)
        if isinstance(r, str):
            print(f"  monitor ({MONITOR_REG}): FAIL - {r}")
        else:
            print(f"  monitor ({MONITOR_REG}): {r[0] / 100:.2f} Hz, "
                  f"{r[1] / 100:.2f} A, {r[2] / 10:.1f} V bus")
        r = read_regs(ser, args.addr, LIMITS_REG, 3, args.raw)
        if isinstance(r, str):
            print(f"  limits  ({LIMITS_REG}): FAIL - {r}")
        else:
            print(f"  limits  ({LIMITS_REG}): min {r[0] / 200:.1f} Hz, "
                  f"max {r[2] / 200:.1f} Hz")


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


def main():
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("port", help="serial port, e.g. COM5")
    p.add_argument("--baud", type=int, default=9600)
    p.add_argument("--format", choices=FORMATS, default="8N1")
    p.add_argument("--addr", type=int, default=1)
    p.add_argument("--scan", action="store_true")
    p.add_argument("--raw", action="store_true", help="print raw tx/rx bytes")
    p.add_argument("--rts", choices=("high", "low"),
                   help="drive RTS as the transmit-enable line (for adapters without auto-direction)")
    args = p.parse_args()
    global RTS_MODE
    RTS_MODE = args.rts
    try:
        scan(args) if args.scan else probe(args)
    except serial.SerialException as e:
        sys.exit(f"serial error: {e}")


if __name__ == "__main__":
    main()
