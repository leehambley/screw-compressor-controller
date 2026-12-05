#!/usr/bin/env python3
"""Modbus RTU test server that pretends to be the SAKO SKI-70 VFD.

Speaks the register map in docs/modbus-spec.md (verified on the real drive,
2026-12-05):

  - 9600 baud, 8N1, slave address 1, standard Modbus
  - 0x2000 (write, 0x06): command, 1 = run, 5 = coast stop, 6 = decel stop,
                          7 = fault reset
  - 0x1000 (write, 0x06): speed setpoint, 0..10000 = 0..100.00 % of P0-10
  - 0x7000..0x7004 (read, 0x03): running freq/100, set freq/100,
                          bus voltage/10, output voltage, output current/100
  - 0xF00A..0xF00E (read, 0x03): P0-10 max, P0-11, P0-12 upper, P0-13,
                          P0-14 lower, all in 0.01 Hz
  - anything else: Modbus exception (02 illegal address, 03 illegal value)

It also checks the master's behaviour: it reports requests that arrive less
than --min-gap-ms after the previous one (the controller's command gap is
250 ms and routine traffic is 2 s apart, see config.rs), and can go silent
on its own (--silent-after) to exercise the controller's comms-lost handling.
It does NOT reproduce the real drive's unexplained silent periods.

Run against a USB-to-RS485 adapter wired to the controller's Modbus lines
in place of the real VFD:

    python3 tools/vfd_sim.py COM8

Run with no arguments to list available serial ports. While running, type
'status', 'drop' (toggle simulated silence), or 'quit' at the prompt.
"""
import argparse
import struct
import sys
import threading
import time

import serial
import serial.tools.list_ports

CMD_REG = 0x2000
SETPOINT_REG = 0x1000
MONITOR_BASE = 0x7000
MONITOR_COUNT = 5
PARAM_BASE = 0xF00A
PARAM_COUNT = 5
MAX_READ_REGS = 12

FUNC_READ_HOLDING = 0x03
FUNC_WRITE_SINGLE = 0x06

EXC_ILLEGAL_ADDRESS = 0x02
EXC_ILLEGAL_VALUE = 0x03


def crc16(data: bytes) -> int:
    crc = 0xFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            if crc & 1:
                crc = (crc >> 1) ^ 0xA001
            else:
                crc >>= 1
    return crc


class VfdState:
    def __init__(self, max_hz: float, upper_hz: float, lower_hz: float, ramp_s: float):
        self.lock = threading.Lock()
        self.running = False
        self.coasting = False
        self.setpoint_hz = 0.0
        self.freq_hz = 0.0
        self.max_hz = max_hz
        self.upper_hz = upper_hz
        self.lower_hz = lower_hz
        self.ramp_hz_per_s = max_hz / ramp_s
        self.drop_responses = False
        self.requests = 0
        self.min_gap_s = None
        self.last_request_at = None
        self._last_tick = time.monotonic()

    def tick(self) -> None:
        now = time.monotonic()
        with self.lock:
            dt = now - self._last_tick
            self._last_tick = now
            if self.coasting:
                self.freq_hz = max(0.0, self.freq_hz - 4 * self.ramp_hz_per_s * dt)
                return
            target = min(self.setpoint_hz, self.upper_hz) if self.running else 0.0
            if self.freq_hz < target:
                self.freq_hz = min(target, self.freq_hz + self.ramp_hz_per_s * dt)
            elif self.freq_hz > target:
                self.freq_hz = max(target, self.freq_hz - self.ramp_hz_per_s * dt)

    def command(self, value: int) -> bool:
        with self.lock:
            if value == 1:
                self.running, self.coasting = True, False
            elif value == 6:
                self.running = False
            elif value == 5:
                self.running, self.coasting = False, True
            elif value == 7:
                pass
            else:
                return False
        return True

    def set_setpoint_raw(self, raw: int) -> bool:
        if raw > 10000:
            return False
        with self.lock:
            self.setpoint_hz = raw / 10000.0 * self.max_hz
        return True

    def monitor_regs(self) -> list[int]:
        with self.lock:
            freq, set_hz, running = self.freq_hz, self.setpoint_hz, self.running
        out_v = int(freq * 8.3)
        current_a = 0.0 if freq <= 0.01 else 3.0 + freq * 0.08
        bus_v = 585.0
        return [
            int(round(freq * 100)) & 0xFFFF,
            int(round(set_hz * 100)) & 0xFFFF,
            int(round(bus_v * 10)) & 0xFFFF,
            out_v & 0xFFFF,
            int(round(current_a * 100)) & 0xFFFF,
        ]

    def param_regs(self) -> list[int]:
        return [
            int(round(self.max_hz * 100)),
            0,
            int(round(self.upper_hz * 100)),
            0,
            int(round(self.lower_hz * 100)),
        ]

    def note_request(self, min_gap_ms: float) -> None:
        now = time.monotonic()
        if self.last_request_at is not None:
            gap = now - self.last_request_at
            if self.min_gap_s is None or gap < self.min_gap_s:
                self.min_gap_s = gap
            if gap * 1000 < min_gap_ms:
                print(f"[timing] request only {gap * 1000:.0f} ms after the previous one (< {min_gap_ms:.0f})")
        self.last_request_at = now
        self.requests += 1


def read_request(ser: serial.Serial, slave_addr: int, verbose: bool) -> bytes | None:
    addr = ser.read(1)
    if not addr or addr[0] != slave_addr:
        return None
    func = ser.read(1)
    if not func or func[0] not in (FUNC_READ_HOLDING, FUNC_WRITE_SINGLE):
        return None
    rest = ser.read(6)  # 4 parameter bytes + 2 CRC bytes
    if len(rest) != 6:
        return None
    frame = addr + func + rest
    if verbose:
        print(f"[rx] {frame.hex(' ')}")
    if crc16(frame[:-2]) != struct.unpack("<H", frame[-2:])[0]:
        print(f"[modbus] CRC mismatch, dropping: {frame.hex(' ')}")
        return None
    return frame


def exception(addr: int, func: int, code: int) -> bytes:
    resp = bytes([addr, func | 0x80, code])
    return resp + struct.pack("<H", crc16(resp))


def read_registers(state: VfdState, start: int, count: int) -> list[int] | int:
    """Register values, or an exception code."""
    if count < 1 or count > MAX_READ_REGS:
        return EXC_ILLEGAL_VALUE
    if MONITOR_BASE <= start and start + count <= MONITOR_BASE + MONITOR_COUNT:
        return state.monitor_regs()[start - MONITOR_BASE:start - MONITOR_BASE + count]
    if PARAM_BASE <= start and start + count <= PARAM_BASE + PARAM_COUNT:
        return state.param_regs()[start - PARAM_BASE:start - PARAM_BASE + count]
    return EXC_ILLEGAL_ADDRESS


def handle_write(state: VfdState, reg: int, value: int) -> int | None:
    """None on success, or an exception code."""
    if reg == CMD_REG:
        if not state.command(value):
            return EXC_ILLEGAL_VALUE
        label = {1: "RUN", 5: "COAST STOP", 6: "DECEL STOP", 7: "FAULT RESET"}.get(value, "?")
        print(f"[vfd] command <- {value} ({label})")
        return None
    if reg == SETPOINT_REG:
        if not state.set_setpoint_raw(value):
            return EXC_ILLEGAL_VALUE
        print(f"[vfd] setpoint <- {value} = {state.setpoint_hz:.2f} Hz")
        return None
    print(f"[vfd] write to unmodeled register 0x{reg:04X} = {value}")
    return EXC_ILLEGAL_ADDRESS


def serve(ser, state, slave_addr, verbose, stop_event, min_gap_ms, reply_delay_s, silent_at) -> None:
    while not stop_event.is_set():
        frame = read_request(ser, slave_addr, verbose)
        if frame is None:
            continue
        state.note_request(min_gap_ms)
        addr, func = frame[0], frame[1]
        if func == FUNC_READ_HOLDING:
            start, count = struct.unpack(">HH", frame[2:6])
            regs = read_registers(state, start, count)
            if isinstance(regs, int):
                print(f"[modbus] exception {regs:02X} for read 0x{start:04X} x{count}")
                resp = exception(addr, func, regs)
            else:
                resp = bytes([addr, func, len(regs) * 2])
                resp += b"".join(struct.pack(">H", r) for r in regs)
                resp += struct.pack("<H", crc16(resp))
        else:
            reg, value = struct.unpack(">HH", frame[2:6])
            code = handle_write(state, reg, value)
            resp = frame if code is None else exception(addr, func, code)  # writes are echoed

        if state.drop_responses or (silent_at is not None and time.monotonic() >= silent_at):
            print("[modbus] silent: suppressing response (simulated comms loss)")
            continue
        time.sleep(reply_delay_s)
        ser.write(resp)
        ser.flush()
        if verbose:
            print(f"[tx] {resp.hex(' ')}")


def ticker(state: VfdState, stop_event: threading.Event) -> None:
    while not stop_event.is_set():
        state.tick()
        time.sleep(0.05)


def command_loop(state: VfdState, stop_event: threading.Event) -> None:
    print("Commands: status | drop | quit")
    while not stop_event.is_set():
        try:
            line = input().strip()
        except EOFError:
            stop_event.set()
            return
        if line == "status":
            with state.lock:
                gap = f"{state.min_gap_s * 1000:.0f} ms" if state.min_gap_s is not None else "n/a"
                print(
                    f"[cmd] running={state.running} coasting={state.coasting} "
                    f"setpoint={state.setpoint_hz:.2f}Hz freq={state.freq_hz:.2f}Hz "
                    f"requests={state.requests} min_gap={gap} drop={state.drop_responses}"
                )
        elif line == "drop":
            with state.lock:
                state.drop_responses = not state.drop_responses
            print(f"[cmd] drop_responses = {state.drop_responses}")
        elif line in ("quit", "exit"):
            stop_event.set()
        elif line:
            print(f"[cmd] unknown command: {line}")


def list_ports() -> None:
    ports = list(serial.tools.list_ports.comports())
    if not ports:
        print("No serial ports found.", file=sys.stderr)
        return
    print("Available serial ports:")
    for p in ports:
        print(f"  {p.device}  {p.description}")


def main() -> None:
    parser = argparse.ArgumentParser(description="Modbus RTU test server emulating the SAKO SKI-70 VFD.")
    parser.add_argument("port", nargs="?", help="Serial device, e.g. COM8 or /dev/tty.usbserial-XXXX")
    parser.add_argument("--baud", type=int, default=9600, help="matches config::MODBUS_BAUD_RATE")
    parser.add_argument("--slave-addr", type=int, default=1)
    parser.add_argument("--max-hz", type=float, default=50.0, help="P0-10")
    parser.add_argument("--upper-hz", type=float, default=50.0, help="P0-12")
    parser.add_argument("--lower-hz", type=float, default=0.0, help="P0-14")
    parser.add_argument("--ramp-s", type=float, default=20.0, help="seconds for 0 to max (the real drive: 20)")
    parser.add_argument("--reply-delay-ms", type=float, default=20.0, help="the real drive answers in about 20 ms")
    parser.add_argument("--min-gap-ms", type=float, default=250.0, help="warn when requests come closer than this")
    parser.add_argument("--silent-after", type=float, default=None, metavar="SECONDS", help="stop answering after this long")
    parser.add_argument("-v", "--verbose", action="store_true", help="log raw frame bytes")
    args = parser.parse_args()

    if not args.port:
        list_ports()
        print("\nRe-run with one of the above as the port argument.")
        return

    ser = serial.Serial(args.port, args.baud, bytesize=8, parity="N", stopbits=1, timeout=0.2)
    state = VfdState(args.max_hz, args.upper_hz, args.lower_hz, args.ramp_s)
    stop_event = threading.Event()
    silent_at = time.monotonic() + args.silent_after if args.silent_after is not None else None

    print(f"VFD sim listening on {args.port} @ {args.baud} 8N1, slave addr {args.slave_addr}")
    print(f"P0-10 {args.max_hz} Hz, P0-12 {args.upper_hz} Hz, P0-14 {args.lower_hz} Hz, ramp {args.ramp_s} s")

    threads = [
        threading.Thread(target=ticker, args=(state, stop_event), daemon=True),
        threading.Thread(
            target=serve,
            args=(ser, state, args.slave_addr, args.verbose, stop_event, args.min_gap_ms,
                  args.reply_delay_ms / 1000.0, silent_at),
            daemon=True,
        ),
    ]
    for t in threads:
        t.start()

    try:
        if sys.stdin.isatty():
            command_loop(state, stop_event)
        else:
            print("stdin is not a tty; skipping command prompt (Ctrl+C to stop)")
            while not stop_event.is_set():
                time.sleep(0.5)
    except KeyboardInterrupt:
        stop_event.set()
    finally:
        ser.close()


if __name__ == "__main__":
    main()
