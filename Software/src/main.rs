#![no_std]
#![no_main]

extern crate alloc;

mod alarm;
mod alarm_pattern;
mod board;
mod config;
mod modbus;
mod outputs;
mod pid;
mod sensors;
mod state_machine;
mod storage;
mod ui;
mod valve;
mod vfd;

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use esp_hal::interrupt::software::SoftwareInterruptControl;
use esp_hal::peripherals::{DMA_CH0, LCD_CAM};
use esp_hal::system::Stack;
use esp_rtos::embassy::Executor;
use embassy_time::{Duration, Instant, Ticker, Timer};
use esp_backtrace as _;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};
use embassy_embedded_hal::shared_bus::asynch::i2c::I2cDevice;
use modbus::SkiVfd;
use static_cell::StaticCell;
use state_machine::{Controller, FaultReason, State};
use storage::CounterStore;
use ui::{UiEvent, UiState};
use valve::PwmValve;

use board::ads1115::Ads1115;
use board::display::{self, Display};
use board::gt911::Gt911;
use board::pca9685::Pca9685;
use board::st7701::St7701;
use board::ch32_exio::Ch32Exio;

esp_bootloader_esp_idf::esp_app_desc!();

/// Piggyback ADC channels (see Piggyback/README.md).
mod adc {
    // U1 at 0x48
    pub const PRESSURE_1: u8 = 0;
    pub const PRESSURE_2: u8 = 1;
    pub const SUPPLY_HALF: u8 = 2; // 3V3_A / 2
    pub const SAFE_HALF: u8 = 3; // SAFE / 2
    // U2 at 0x49
    pub const NTC_ROTOR: u8 = 0;
    pub const NTC_ROTOR_2: u8 = 1;
    pub const NTC_MOTOR: u8 = 2;
    pub const TEMP_OK_HALF: u8 = 3; // TEMP_OK / 2
    /// Conversions averaged per reading.
    pub const SAMPLES: usize = 2;
}

/// One round of piggyback readings.
struct Readings {
    pressure_v: Option<f32>,
    pressure2_v: Option<f32>,
    rotor_ratio: Option<f32>,
    rotor2_ratio: Option<f32>,
    motor_ratio: Option<f32>,
    interlock_ok: Option<bool>,
    hw_temp_ok: Option<bool>,
}

async fn read_piggyback(pressure_adc: &mut Ads1115, ntc_adc: &mut Ads1115) -> Readings {
    let n = adc::SAMPLES;
    let pressure_v = pressure_adc.read_mean_v(adc::PRESSURE_1, n).await.ok();
    let pressure2_v = pressure_adc.read_mean_v(adc::PRESSURE_2, n).await.ok();
    let supply = pressure_adc.read_mean_v(adc::SUPPLY_HALF, n).await.ok().map(|v| v * 2.0);
    let safe = pressure_adc.read_mean_v(adc::SAFE_HALF, 1).await.ok().map(|v| v * 2.0);
    let ratio = |v: Option<f32>| match (v, supply) {
        (Some(v), Some(s)) if s > 2.5 => Some(v / s),
        _ => None,
    };
    let rotor_ratio = ratio(ntc_adc.read_mean_v(adc::NTC_ROTOR, n).await.ok());
    let rotor2_ratio = ratio(ntc_adc.read_mean_v(adc::NTC_ROTOR_2, n).await.ok());
    let motor_ratio = ratio(ntc_adc.read_mean_v(adc::NTC_MOTOR, n).await.ok());
    let temp_ok = ntc_adc.read_mean_v(adc::TEMP_OK_HALF, 1).await.ok().map(|v| v * 2.0);
    // Logic levels from 3V3_D seen through a 10k/10k divider: high is ~3.3V.
    let high = |v: Option<f32>| v.map(|v| v > 1.65);
    Readings {
        pressure_v,
        pressure2_v,
        rotor_ratio,
        rotor2_ratio,
        motor_ratio,
        interlock_ok: high(safe),
        hw_temp_ok: high(temp_ok),
    }
}


/// Core 1 runs the display and the UI; core 0 runs everything else.
static APP_STACK: StaticCell<Stack<{ 48 * 1024 }>> = StaticCell::new();
static APP_EXECUTOR: StaticCell<Executor> = StaticCell::new();
static DISPLAY_UP: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Starts the panel on this (second) core and runs the UI. Touch stays on
/// core 0: it shares the async I2C bus, which can't leave the core it was
/// created on, and reaches the UI through `ui::touch_task`.
#[embassy_executor::task]
async fn ui_core(
    spawner: Spawner,
    lcd_cam: LCD_CAM<'static>,
    dma: DMA_CH0<'static>,
    pins: display::Pins,
    fb: usize,
) {
    let display = unsafe { Display::start(lcd_cam, dma, pins, fb as *mut u8) };
    DISPLAY_UP.signal(());
    spawner.spawn(ui::task(display)).unwrap();
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    esp_println::logger::init_logger_from_env();

    // Octal PSRAM at 80 MHz as in Waveshare's demos (esp-hal defaults to
    // 40 MHz, which can't feed the 16 MHz panel clock: the picture drifts).
    let peripherals = esp_hal::init(
        esp_hal::Config::default()
            .with_cpu_clock(esp_hal::clock::CpuClock::max())
            .with_psram(esp_hal::psram::PsramConfig {
                ram_frequency: esp_hal::psram::SpiRamFreq::Freq80m,
                ..Default::default()
            }),
    );

    log::info!("compressor-controller booting");

    // esp-rtos owns one hardware timer + one software interrupt to drive
    // the Embassy executor and its timer queue — this is the "RTOS" layer
    // everything else (sensor poll, Modbus comms, state machine tick,
    // button debounce) gets spawned as tasks on top of.
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0);


    // PSRAM: the first 768 KB is the framebuffer, the rest is heap (Slint).
    // Internal RAM gets a small heap of its own for anything that needs it.
    esp_alloc::heap_allocator!(size: 64 * 1024);
    let (psram, psram_len) = esp_hal::psram::psram_raw_parts(&peripherals.PSRAM);
    assert!(psram_len > display::FB_BYTES, "no PSRAM?");
    unsafe {
        esp_alloc::HEAP.add_region(esp_alloc::HeapRegion::new(
            psram.add(display::FB_BYTES),
            psram_len - display::FB_BYTES,
            esp_alloc::MemoryCapability::External.into(),
        ));
    }

    // One I2C bus for everything: touch, CH32 expander and RTC on the Waveshare,
    // the ADCs and PWM chip on the piggyback (through H4). 100 kHz because
    // the piggyback hangs off a harness.
    let i2c = I2c::new(peripherals.I2C0, I2cConfig::default().with_frequency(Rate::from_khz(100)))
        .unwrap()
        .with_sda(peripherals.GPIO15)
        .with_scl(peripherals.GPIO7)
        .into_async();
    static I2C_BUS: StaticCell<board::Bus> = StaticCell::new();
    let bus: &'static board::Bus = I2C_BUS.init(embassy_sync::mutex::Mutex::new(i2c));
    let dev = || I2cDevice::new(bus);

    // Panel and touch reset through the CH32 expander, as Waveshare's V4
    // demo does it but with SYS_EN (the power latch) held high throughout.
    // GPIO16 is SYS_OUT on Rev 4.0 and is left alone.
    let mut exio = Ch32Exio::new(dev(), board::EXIO_RTC_INT, board::EXIO_SYS_EN | board::EXIO_SD_CS).await.ok();
    match exio.as_mut() {
        None => log::error!("ch32 expander not found: no panel reset or backlight"),
        Some(x) => {
            x.backlight_pct(0).await;
            // Hold the panel in reset (it has been since `new`) for 100 ms.
            x.set(board::EXIO_TP_RST | board::EXIO_LCD_RST, false).await;
            Timer::after_millis(100).await;
            x.set(board::EXIO_TP_RST | board::EXIO_LCD_RST, true).await;
            // TP_INT was driven low through the reset, which selects the GT911's
            // address 0x5D. Let go of it now so the GT911 can drive it.
            Timer::after_millis(60).await;
            x.set_inputs(board::EXIO_INPUTS).await;
        }
    }
    Timer::after_millis(200).await;

    let mut lcd = St7701 {
        cs: Output::new(peripherals.GPIO42, Level::High, OutputConfig::default()),
        sck: Output::new(peripherals.GPIO2, Level::High, OutputConfig::default()),
        sda: Output::new(peripherals.GPIO1, Level::Low, OutputConfig::default()),
    };
    lcd.init().await;

    // The display's refill and vsync interrupts bind to the core that starts
    // it, so it starts on core 1 together with the UI. That keeps the refill
    // away from everything core 0 does with interrupts masked (log lines,
    // flash writes) and away from the control loop's CPU time.
    let fb = psram as usize;
    let lcd_cam = peripherals.LCD_CAM;
    let dma = peripherals.DMA_CH0;
    let pins = display::Pins {
        pclk: peripherals.GPIO41,
        de: peripherals.GPIO40,
        hsync: peripherals.GPIO38,
        vsync: peripherals.GPIO39,
        b: (peripherals.GPIO5, peripherals.GPIO45, peripherals.GPIO48, peripherals.GPIO47, peripherals.GPIO21),
        g: (
            peripherals.GPIO14,
            peripherals.GPIO13,
            peripherals.GPIO12,
            peripherals.GPIO11,
            peripherals.GPIO10,
            peripherals.GPIO9,
        ),
        r: (peripherals.GPIO46, peripherals.GPIO3, peripherals.GPIO8, peripherals.GPIO18, peripherals.GPIO17),
    };
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    let app_stack = APP_STACK.init(Stack::new());
    esp_rtos::start_second_core(
        peripherals.CPU_CTRL,
        sw_int.software_interrupt0,
        sw_int.software_interrupt1,
        app_stack,
        move || {
            let executor = APP_EXECUTOR.init(Executor::new());
            executor.run(|spawner| {
                spawner.spawn(ui_core(spawner, lcd_cam, dma, pins, fb)).unwrap();
            });
        },
    );
    DISPLAY_UP.wait().await;
    if let Some(x) = exio.as_mut() {
        x.backlight_pct(config::BACKLIGHT_PCT).await;
    }
    // The GT911 picks its address from INT at the end of reset and, in the wrong
    // state, comes up with an empty config and never reports a touch. Check it
    // and reset it again (INT low through the reset) until it's right.
    let mut touch = None;
    for attempt in 0..20 {
        touch = Gt911::probe(dev()).await;
        if touch.is_some() {
            break;
        }
        log::warn!("gt911 not configured (attempt {attempt}), resetting it");
        let Some(x) = exio.as_mut() else { break };
        x.set_inputs(board::EXIO_RTC_INT).await; // TP_INT becomes an output...
        x.set(board::EXIO_TP_INT | board::EXIO_TP_RST, false).await; // ...driven low
        Timer::after_millis(20).await;
        x.set(board::EXIO_TP_RST, true).await;
        Timer::after_millis(60).await;
        x.set_inputs(board::EXIO_INPUTS).await;
        Timer::after_millis(150).await;
    }
    let touch = match touch {
        Some(t) => t,
        None => {
            log::error!("gt911: no working touch controller, touch disabled");
            Gt911::new(dev()).await
        }
    };
    spawner.spawn(ui::touch_task(touch)).unwrap();
    // From here the alarm task is the expander's only user.
    if let Some(x) = exio {
        spawner.spawn(alarm::task(x)).unwrap();
    }

    // Piggyback. A missing piggyback is logged and shows on the status bar
    // (interlock unreadable); the controller won't run without pressure.
    let mut pressure_adc = Ads1115::new(dev(), board::ADDR_ADS_PRESSURE);
    let mut ntc_adc = Ads1115::new(dev(), board::ADDR_ADS_NTC);
    let pca = match Pca9685::new(dev(), board::ADDR_PCA9685, config::VALVE_PWM_HZ).await {
        Ok(p) => Some(p),
        Err(()) => {
            log::error!("pca9685 not found: valves can't be driven, watchdog not armed");
            None
        }
    };
    spawner.spawn(outputs::task(pca)).unwrap();
    let solenoid_unload = PwmValve::new(outputs::CH_START_ASSIST, "start-assist");
    let solenoid_drain = PwmValve::new(outputs::CH_DRAIN, "drain");

    // Modbus RTU to the SKI-70 through the onboard SP3485, whose DE is
    // switched by an RC timer on TX; A/B leave on H4 and the piggyback passes
    // them to a terminal. Rev 4.0 schematic: GPIO43 is the transceiver's RO,
    // GPIO44 its DI. The log is on USB-Serial-JTAG.
    let modbus_uart = Uart::new(
        peripherals.UART0,
        UartConfig::default().with_baudrate(config::MODBUS_BAUD_RATE),
    )
    .unwrap()
    .with_tx(peripherals.GPIO44)
    .with_rx(peripherals.GPIO43)
    .into_async();

    // From here the drive is reachable only through `vfd::task`: nothing else
    // holds the UART or the driver, so there is one schedule and no way for
    // two tasks to talk over each other.
    spawner.spawn(vfd::task(SkiVfd::new(modbus_uart))).unwrap();
    let store = CounterStore::new(peripherals.FLASH);
    let mut controller = Controller::new(store, solenoid_unload, solenoid_drain);

    log::info!(
        "counters at boot: {} starts, {}s runtime, setpoint {:.1} bar",
        controller.counters().total_starts,
        controller.counters().total_runtime_s,
        controller.setpoint_bar()
    );

    let mut ticker = Ticker::every(Duration::from_millis(config::ADC_SAMPLE_MS));
    let mut last_tick = Instant::now();
    let mut pressure_bar: Option<f32> = None;
    let mut temp_c: Option<f32> = None;
    let mut sensor_fault_ticks: u8 = 0;
    let mut interlock_ok: Option<bool> = None;
    let mut hw_temp_ok: Option<bool> = None;

    // One task, two wake-ups: the control tick every ADC_SAMPLE_MS, and HMI
    // input as soon as it arrives (so +/- and the hold buttons respond
    // immediately rather than on the next tick). Either way the display
    // gets a fresh UiState afterwards.
    loop {
        match select(ticker.next(), ui::EVENTS.receive()).await {
            Either::First(()) => {
                let r = read_piggyback(&mut pressure_adc, &mut ntc_adc).await;
                if let Some(v) = r.pressure_v {
                    log::info!("adc: P1 {v:.3}V {:.2}mA", sensors::loop_current_ma(v));
                }
                if let Some(v) = r.pressure2_v {
                    log::info!(
                        "adc: P2 {v:.3}V {:.2}mA = {:.2} bar",
                        sensors::loop_current_ma(v),
                        sensors::pressure_bar(v)
                    );
                }
                let temp = |ratio: Option<f32>| {
                    ratio.filter(|&q| !sensors::ntc_sensor_fault(q)).map(sensors::ntc_temp_c)
                };
                pressure_bar = r
                    .pressure_v
                    .filter(|&v| !sensors::pressure_sensor_fault(v))
                    .map(sensors::pressure_bar);
                temp_c = temp(r.rotor_ratio);
                log::debug!(
                    "temps: rotor {temp_c:?}, rotor2 {:?}, motor {:?}",
                    temp(r.rotor2_ratio),
                    temp(r.motor_ratio)
                );
                interlock_ok = r.interlock_ok;
                hw_temp_ok = r.hw_temp_ok;

                let now = Instant::now();
                let dt_s = now.duration_since(last_tick).as_millis() as f32 / 1000.0;
                last_tick = now;

                controller.poll_vfd();

                // A bad sensor only faults the machine once it's been asked
                // to run (or is running). Stopped and idle, it's shown as a
                // warning on tStatus instead of demanding a RESET.
                let wants_to_run = controller.enabled() || controller.state != State::Idle;
                let sensor_fault = match (pressure_bar, temp_c) {
                    (None, _) => Some(FaultReason::PressureSensorFault),
                    (Some(_), None) if config::TEMP_SENSOR_REQUIRED => {
                        Some(FaultReason::TempSensorFault)
                    }
                    _ => None,
                };
                match (sensor_fault, pressure_bar) {
                    (Some(reason), _) => {
                        log::warn!("sensor fault: {reason:?}");
                        // Skips this tick (outputs hold) until confirmed —
                        // see FAULT_CONFIRM_TICKS.
                        if state_machine::confirmed(&mut sensor_fault_ticks, true)
                            && wants_to_run
                            && controller.state != State::Fault
                        {
                            controller.report_fault(reason).await;
                        }
                    }
                    (None, Some(bar)) => {
                        state_machine::confirmed(&mut sensor_fault_ticks, false);
                        log::info!("pressure: {bar:.2} bar, temp: {temp_c:?}, coil {}, {:?}, motor {:?}Hz {:?}A, safe {:?} temp_ok {:?}", if controller.assist_open() { "off" } else { "on" }, controller.state, controller.motor_hz(), controller.motor_amps(), r.interlock_ok, r.hw_temp_ok);
                        controller.tick(bar, temp_c, dt_s).await;
                    }
                    (None, None) => unreachable!("no pressure is always a sensor fault"),
                }
            }
            Either::Second(event) => match event {
                UiEvent::RunState => controller.toggle_run(),
                UiEvent::SetPointUp => controller.adjust_setpoint(config::SETPOINT_STEP_BAR),
                UiEvent::SetPointDown => controller.adjust_setpoint(-config::SETPOINT_STEP_BAR),
                UiEvent::Unload(held) => controller.set_unload_hold(held),
                UiEvent::Purge(held) => controller.set_drain_hold(held),
            },
        }

        controller.service(Instant::now());
        outputs::control_alive();
        let faulted = controller.fault.is_some();
        outputs::set_duty(outputs::CH_LED_OK, if faulted { 0 } else { 10 });
        outputs::set_duty(outputs::CH_LED_FAULT, if faulted { 50 } else { 0 });
        let ui_state = UiState {
            pressure_bar,
            temp_c,
            setpoint_bar: controller.setpoint_bar(),
            restart_below_bar: controller.load_threshold_bar(),
            unload_above_bar: controller.unload_threshold_bar(),
            motor_hz: controller.motor_hz(),
            motor_amps: controller.motor_amps(),
            vfd_comms_ok: controller.vfd_comms_ok(),
            state: controller.state,
            fault: controller.fault,
            enabled: controller.enabled(),
            clamp: controller.speed_clamp(),
            assist_open: controller.assist_open(),
            unload_held: controller.unload_held(),
            drain_open: controller.drain_open(),
            idle_stop_in_s: controller.idle_stop_in_s(),
            interlock_ok,
            hw_temp_ok,
        };
        alarm::LEVEL.signal(alarm::level(&ui_state, Instant::now().as_millis()));
        ui::STATE.signal(ui_state);
    }
}
