// SPDX-License-Identifier: GPL-2.0-only
//
// The register tables, values and the order of the steps in this file come from Linux's
// drivers (from Linux 6.x; https://kernel.org), changed into Rust and to what the
// Surface Go needs, 2026. Their authors' lines:
//
//   TPS68470 power chip: include/linux/mfd/tps68470.h, drivers/clk/clk-tps68470.c,
//   drivers/regulator/tps68470-regulator.c, drivers/gpio/gpio-tps68470.c, its LED driver, and
//   drivers/platform/x86/intel/int3472/tps68470_board_data.c (GPL-2.0)
//     Copyright (C) 2017, 2018 Intel Corporation
//     Copyright (c) 2021 Red Hat Inc.
//     Copyright (c) 2021 Dan Scally <djrscally@gmail.com>
//     Authors: Hans de Goede, Zaikuo Wang, Tianshu Qiu, Jian Xu Zheng, Yuning Pu,
//     Antti Laakso, Rajmohan Mani
//   OV8865, back camera: drivers/media/i2c/ov8865.c (GPL-2.0-or-later)
//     Copyright 2020 Kévin L'hôpital <kevin.lhopital@bootlin.com>
//     Copyright 2020 Bootlin
//     Author: Paul Kocialkowski
//   OV5693, front camera: drivers/media/i2c/ov5693.c (GPL-2.0)
//     Copyright (c) 2013 Intel Corporation. All Rights Reserved.
//   OV7251, infrared camera: drivers/media/i2c/ov7251.c (GPL-2.0)
//     Copyright (c) 2017-2018, The Linux Foundation. All rights reserved.
//     Copyright (c) 2017-2018, Linaro Ltd.
//     Author: Todor Tomov
//   Focus motor (DW9719 family): drivers/media/i2c/dw9719.c (GPL-2.0)
//     Copyright (c) 2012 Intel Corporation
//     Author: Daniel Scally

//! The camera chips: the power chip, the three sensors and the focus motor.

use crate::sys::{Text, i2c, log, pause, text};

/// How a camera is wired (from the system, which has it from the firmware).
#[derive(Clone, Copy)]
pub struct Wires {
    /// The sensor.
    pub bus: u8,
    pub address: u8,
    /// The power chip.
    pub power_bus: u8,
    pub power_address: u8,
}

/// The front camera's picture: the full 2592x1944 area, binned 2x2.
pub const WIDTH: usize = 1296;
pub const HEIGHT: usize = 972;
/// 419.2 MHz CSI-2 link, 167.68 Mpixel/s, 2688 clocks per line.
pub const LINK_FREQ: i64 = 419_200_000;
const VTS: u16 = 1038;
/// Longest exposure (lines) in a frame of the usual length.
const LINES: u32 = VTS as u32 - 8;
/// In the dark one frame may last as long as this many usual ones.
const NIGHT_FRAMES: u32 = 4;

/// The back camera's, binned 2x2, about 30 a second.
pub const REAR_W: usize = 1632;
pub const REAR_H: usize = 1224;
pub const REAR_LINK_FREQ: i64 = 360_000_000;
const REAR_VTS: u32 = 1248;

/// The infrared camera's.
pub const IR_W: usize = 640;
pub const IR_H: usize = 480;
pub const IR_LINK_FREQ: i64 = 319_200_000;
const IR_VTS: u32 = 0x6bc;

fn pmic_write(bus: u8, addr: u8, reg: u8, val: u8) -> Result<(), Text> {
    i2c(bus, addr, &[reg, val], &mut []).map_err(|e| text!("I2C{bus} PMIC {addr:#04x} write {reg:#04x}: {e}"))
}

fn pmic_read(bus: u8, addr: u8, reg: u8) -> Result<u8, Text> {
    let mut v = [0u8; 1];
    i2c(bus, addr, &[reg], &mut v).map_err(|e| text!("I2C{bus} PMIC {addr:#04x} read {reg:#04x}: {e}"))?;
    Ok(v[0])
}

/// Read a 16-bit-addressed register block from a camera sensor.
fn sensor_read(bus: u8, addr: u8, reg: u16, out: &mut [u8]) -> Result<(), Text> {
    i2c(bus, addr, &reg.to_be_bytes(), out).map_err(|e| text!("I2C{bus} {addr:#04x} reg {reg:#06x}: {e}"))
}

fn sensor_write(bus: u8, addr: u8, reg: u16, val: u8) -> Result<(), Text> {
    let [h, l] = reg.to_be_bytes();
    i2c(bus, addr, &[h, l, val], &mut []).map_err(|e| text!("I2C{bus} {addr:#04x} write {reg:#06x}: {e}"))
}

/// Have the sensor send pictures, or stop.
pub fn stream(bus: u8, addr: u8, on: bool) {
    let _ = sensor_write(bus, addr, 0x0100, on as u8);
}

/// Power the IR camera and wait until it answers.
pub fn ir_power(wires: &Wires) -> Result<(), Text> {
    let (pb, pa, bus, addr) = (wires.power_bus, wires.power_address, wires.bus, wires.address);
    let rev = tps68470_ir_power_on(pb, pa).map_err(|e| text!("power chip did not respond: {e}"))?;
    let mut id = [0u8; 2];
    let mut last = text!("");
    for _ in 0..12 {
        match sensor_read(bus, addr, 0x300A, &mut id) {
            Ok(()) => {
                let v = u16::from_be_bytes(id);
                let known = if v == 0x7750 { " = OV7251" } else { " (expected 0x7750 for OV7251)" };
                log(text!("IR camera on I2C{bus} at {addr:#04x} (power chip rev {rev:#04x}): chip id {v:#06x}{known}"));
                return Ok(());
            }
            Err(e) => last = e,
        }
        pause(20_000);
    }
    tps68470_dump(pb, pa);
    tps68470_ir_power_off(pb, pa);
    Err(text!("IR camera did not answer after 12 tries: {last}"))
}

/// Move the lens: 0 = far (infinity) .. 1023 = near.
pub fn vcm_move(bus: u8, pos: u16) -> Result<(), Text> {
    let pos = pos.min(1023);
    i2c(bus, VCM_ADDR, &[0x03, (pos >> 8) as u8, pos as u8], &mut []).map_err(|e| text!("focus motor: {e}"))
}

/// Turn on the regulators, clock and enable GPIO the OV7251 IR camera needs.
/// LDO selector = (microvolts - 875000) / 17800; CORE/buck = (uV - 900000) / 25000.
fn tps68470_ir_power_on(bus: u8, addr: u8) -> Result<u8, Text> {
    let rev = pmic_read(bus, addr, 0xFF)?; // REVID: confirms the chip answers
    // Regulator voltages for INT347E: vdda 2.8152 V (AUX1), vdddo/vddd 1.8006 V (AUX2/VSIO/VIO).
    pmic_write(bus, addr, 0x3D, 109)?; // VAUX1VAL 2.8152 V
    pmic_write(bus, addr, 0x3E, 52)?;  // VAUX2VAL 1.8006 V
    pmic_write(bus, addr, 0x3F, 52)?;  // VIOVAL  1.8006 V
    pmic_write(bus, addr, 0x40, 52)?;  // VSIOVAL 1.8006 V
    // Enable the regulators.
    pmic_write(bus, addr, 0x43, 0x03)?; // S_I2C_CTL: VIO/VSIO on (enable field is both low bits)
    pmic_write(bus, addr, 0x45, 0x01)?; // VAUX1CTL on
    pmic_write(bus, addr, 0x46, 0x01)?; // VAUX2CTL on
    pause(2_000);
    // 19.2 MHz clock from the crystal through the PLL (Linux clk table, index 0).
    pmic_write(bus, addr, 0x06, 1)?;    // POSTDIV2
    pmic_write(bus, addr, 0x07, 3)?;    // BOOSTDIV
    pmic_write(bus, addr, 0x08, 2)?;    // BUCKDIV
    pmic_write(bus, addr, 0x09, 0x03)?; // PLLSWR default
    pmic_write(bus, addr, 0x0A, 170)?;  // XTALDIV
    pmic_write(bus, addr, 0x0B, 32)?;   // PLLDIV
    pmic_write(bus, addr, 0x0C, 1)?;    // POSTDIV
    pmic_write(bus, addr, 0x10, 0x05)?; // CLKCFG2: drive strength 2 mA
    pmic_write(bus, addr, 0x0D, 0xD0)?; // PLLCTL: ext cap default + crystal source
    pmic_write(bus, addr, 0x0F, 0x0A)?; // CLKCFG1: enable outputs A and B
    let pll = pmic_read(bus, addr, 0x0D)?;
    pmic_write(bus, addr, 0x0D, pll | 0x01)?; // PLL enable
    pause(5_000);          // PLL settle
    // GPIO 5 = sensor enable (active high): output CMOS, then drive high.
    pmic_write(bus, addr, 0x1E, 0x02)?; // GPCTL5A: output, push-pull
    let gpdo = pmic_read(bus, addr, 0x27)?;
    pmic_write(bus, addr, 0x27, gpdo | (1 << 5))?; // GPDO bit 5 high
    pause(30_000);  // let regulators, clock and the sensor come up
    Ok(rev)
}

/// Turn the IR camera's power back off (enable low, PLL off, regulators off).
pub fn tps68470_ir_power_off(bus: u8, addr: u8) {
    ir_light(bus, addr, 0);
    if let Ok(gpdo) = pmic_read(bus, addr, 0x27) {
        let _ = pmic_write(bus, addr, 0x27, gpdo & !(1 << 5)); // enable low
    }
    if let Ok(pll) = pmic_read(bus, addr, 0x0D) {
        let _ = pmic_write(bus, addr, 0x0D, pll & !0x01); // PLL off
    }
    let _ = pmic_write(bus, addr, 0x0F, 0x00); // clock outputs tri-state
    let _ = pmic_write(bus, addr, 0x45, 0x00); // VAUX1 off
    let _ = pmic_write(bus, addr, 0x46, 0x00); // VAUX2 off
    let _ = pmic_write(bus, addr, 0x43, 0x00); // VIO/VSIO off
}

/// Print the PMIC registers that matter, so we can see whether power, clock and
/// the enable line really took when the IR sensor doesn't answer.
fn tps68470_dump(bus: u8, addr: u8) {
    let regs: &[(u8, &str)] = &[
        (0x0D, "PLLCTL"), (0x0F, "CLKCFG1"), (0x27, "GPDO"), (0x1E, "GPCTL5A"),
        (0x3D, "VAUX1VAL"), (0x3E, "VAUX2VAL"), (0x40, "VSIOVAL"),
        (0x45, "VAUX1CTL"), (0x46, "VAUX2CTL"), (0x43, "S_I2C_CTL"),
    ];
    for &(r, name) in regs {
        match pmic_read(bus, addr, r) {
            Ok(v) => log(text!("    PMIC {name} ({r:#04x}) = {v:#04x}")),
            Err(e) => log(text!("    PMIC {name} ({r:#04x}): {e}")),
        }
    }
}

/// IR illuminator: the TPS68470 white-LED boost in torch mode. `steps` x 32.5 mA
/// (1..=7, capped by WLEDMAXT); 0 turns it off. Torch has a ~13 s watchdog, so
/// call again every few seconds to keep it lit.
pub fn ir_light(bus: u8, addr: u8, steps: u8) {
    if steps == 0 {
        let _ = pmic_write(bus, addr, 0x36, 0x00); // WLEDCTL off
        let _ = pmic_write(bus, addr, 0x31, 0x38); // VWLEDCTL reset value
        return;
    }
    let s = steps.min(7);
    if pmic_read(bus, addr, 0x36).unwrap_or(0) & 0x07 == 0x05 {
        let _ = pmic_write(bus, addr, 0x36, 0x05); // still on: just kick the watchdog
        return;
    }
    let _ = pmic_write(bus, addr, 0x36, 0x00);
    let _ = pmic_write(bus, addr, 0x2D, s);    // WLEDMAXT (only writable while off)
    let _ = pmic_write(bus, addr, 0x34, s);    // WLEDC1
    let _ = pmic_write(bus, addr, 0x35, s);    // WLEDC2
    let _ = pmic_write(bus, addr, 0x31, 0x39); // VWLEDCTL ENABLE (ramp-down)
    let _ = pmic_write(bus, addr, 0x36, 0x01); // MODE torch
    let _ = pmic_write(bus, addr, 0x36, 0x05); // + EN
}

/// Power the rear camera through the TPS68470 (the order the Linux driver uses:
/// reset and powerdown held, DOVDD, AVDD, DVDD, clock, then release).
pub fn rear_power_on(wires: &Wires) -> Result<(), Text> {
    let (bus, addr) = (wires.power_bus, wires.power_address);
    let rev = pmic_read(bus, addr, 0xFF).map_err(|e| text!("power chip did not respond: {e}"))?;
    let sgpo = pmic_read(bus, addr, 0x22)?;
    pmic_write(bus, addr, 0x22, sgpo & !0b101)?; // S_ENABLE (powerdown) and S_RESETN (reset) low
    pmic_write(bus, addr, 0x40, 52)?; // VSIOVAL 1.8006 V (DOVDD)
    pmic_write(bus, addr, 0x3F, 52)?; // VIOVAL 1.8006 V (must match VSIO)
    pmic_write(bus, addr, 0x41, 109)?; // VAVAL 2.8152 V (AVDD)
    pmic_write(bus, addr, 0x3C, 109)?; // VCMVAL 2.8152 V (focus motor)
    pmic_write(bus, addr, 0x42, 12)?; // VDVAL 1.2 V (DVDD): (uV - 900000) / 25000
    pmic_write(bus, addr, 0x43, 0x03)?; // S_I2C_CTL: VIO + VSIO on
    pmic_write(bus, addr, 0x47, 0x01)?; // VACTL on
    pmic_write(bus, addr, 0x48, 0x01)?; // VDCTL on
    pmic_write(bus, addr, 0x44, 0x01)?; // VCMCTL on
    pause(2_000);
    // 19.2 MHz clock, as for the IR camera.
    pmic_write(bus, addr, 0x06, 1)?;
    pmic_write(bus, addr, 0x07, 3)?;
    pmic_write(bus, addr, 0x08, 2)?;
    pmic_write(bus, addr, 0x09, 0x03)?;
    pmic_write(bus, addr, 0x0A, 170)?;
    pmic_write(bus, addr, 0x0B, 32)?;
    pmic_write(bus, addr, 0x0C, 1)?;
    pmic_write(bus, addr, 0x10, 0x05)?;
    pmic_write(bus, addr, 0x0D, 0xD0)?;
    pmic_write(bus, addr, 0x0F, 0x0A)?;
    let pll = pmic_read(bus, addr, 0x0D)?;
    pmic_write(bus, addr, 0x0D, pll | 0x01)?;
    pause(5_000);
    let sgpo = pmic_read(bus, addr, 0x22)?;
    pmic_write(bus, addr, 0x22, sgpo | 0b101)?; // release reset and powerdown
    pause(12_000);
    let sensor = wires.address;
    let mut id = [0u8; 3];
    let mut last = text!("");
    for _ in 0..10 {
        match sensor_read(wires.bus, sensor, 0x300A, &mut id) {
            Ok(()) => {
                log(text!("rear camera on I2C{} at {sensor:#04x} (power chip rev {rev:#04x}): chip id {:02x}{:02x}{:02x}", wires.bus, id[0], id[1], id[2]));
                if id != [0x00, 0x88, 0x65] {
                    rear_power_off(wires);
                    return Err(text!("unexpected chip id {:02x}{:02x}{:02x}", id[0], id[1], id[2]));
                }
                return Ok(());
            }
            Err(e) => last = e,
        }
        pause(10_000);
    }
    tps68470_dump(bus, addr);
    rear_power_off(wires);
    Err(text!("the rear sensor did not answer: {last}"))
}

pub fn rear_power_off(wires: &Wires) {
    let _ = pmic_write(wires.bus, VCM_ADDR, 0x02, 0x01); // focus motor: shutdown
    let (bus, addr) = (wires.power_bus, wires.power_address);
    if let Ok(sgpo) = pmic_read(bus, addr, 0x22) {
        let _ = pmic_write(bus, addr, 0x22, sgpo & !0b101);
    }
    if let Ok(pll) = pmic_read(bus, addr, 0x0D) {
        let _ = pmic_write(bus, addr, 0x0D, pll & !0x01);
    }
    let _ = pmic_write(bus, addr, 0x0F, 0x00);
    let _ = pmic_write(bus, addr, 0x44, 0x00); // VCM
    let _ = pmic_write(bus, addr, 0x48, 0x00); // DVDD
    let _ = pmic_write(bus, addr, 0x47, 0x00); // AVDD
    let _ = pmic_write(bus, addr, 0x43, 0x00); // VSIO/VIO
    log(text!("rear camera off"));
}

const VCM_ADDR: u8 = 0x0c;
/// Wake the focus motor and set it up the way its datasheet defaults say. Returns its id.
pub fn vcm_on(bus: u8) -> Result<u8, Text> {
    // Shutdown -> standby needs ~100 us; the first write may only wake it.
    let _ = pmic_write(bus, VCM_ADDR, 0x02, 0x00);
    pause(300);
    pmic_write(bus, VCM_ADDR, 0x02, 0x00)?;
    let id = pmic_read(bus, VCM_ADDR, 0x00)?;
    match id {
        0xF1 => {
            // DW9719: ringing control on, SAC mode 4, prescale 0x60.
            pmic_write(bus, VCM_ADDR, 0x02, 0x02)?;
            pmic_write(bus, VCM_ADDR, 0x06, 4 << 4)?;
            pmic_write(bus, VCM_ADDR, 0x07, 0x60)?;
        }
        0xF4 => {
            // DW9761: preload, ringing control, SAC mode 6, prescale 0x3E.
            pmic_write(bus, VCM_ADDR, 0x08, 0x73)?;
            pmic_write(bus, VCM_ADDR, 0x02, 0x02)?;
            pmic_write(bus, VCM_ADDR, 0x06, 0x01 | 6 << 4)?;
            pmic_write(bus, VCM_ADDR, 0x07, 0x3E)?;
        }
        other => return Err(text!("unknown focus motor id {other:#04x}")),
    }
    Ok(id)
}

fn sensor_update(bus: u8, addr: u8, reg: u16, mask: u8, val: u8) -> Result<(), Text> {
    let mut v = [0u8; 1];
    sensor_read(bus, addr, reg, &mut v)?;
    sensor_write(bus, addr, reg, (v[0] & !mask) | (val & mask))
}

/// Set up the OV8865 for 1632x1224 (streaming stays off).
pub fn ov8865_setup(bus: u8, addr: u8) -> Result<(), Text> {
    sensor_write(bus, addr, 0x0103, 0x01)?; // software reset
    pause(5_000);
    sensor_write(bus, addr, 0x0100, 0x00)?; // standby
    for &(r, v) in OV8865_INIT {
        sensor_write(bus, addr, r, v)?;
    }
    sensor_write(bus, addr, 0x3015, 0x01)?; // charge pump
    // MIPI: 4 lanes, lanes in order, end-of-frame, PCLK period.
    sensor_write(bus, addr, 0x3018, 0x72)?;
    sensor_write(bus, addr, 0x3022, 0x01)?;
    sensor_write(bus, addr, 0x4850, 0x10)?;
    sensor_write(bus, addr, 0x4851, 0x32)?;
    sensor_update(bus, addr, 0x3033, 0x20, 0x20)?;
    sensor_write(bus, addr, 0x4837, 0x16)?;
    // ISP: white balance gains and defect correction on, lens correction off; BLC.
    sensor_write(bus, addr, 0x5000, 0x16)?;
    sensor_write(bus, addr, 0x5001, 0x01)?;
    sensor_write(bus, addr, 0x4000, 0xF1)?;
    sensor_write(bus, addr, 0x400d, 0x10)?;
    sensor_write(bus, addr, 0x401f, 0x00)?;
    sensor_write(bus, addr, 0x4034, 0x3f)?;
    // Mode: output 1632x1224, HTS 1923, VTS 1248, auto crop, 2x2 subsampling + vertical binning.
    sensor_write16(bus, addr, 0x3808, REAR_W as u16)?;
    sensor_write16(bus, addr, 0x380c, 1923)?;
    sensor_write16(bus, addr, 0x380a, REAR_H as u16)?;
    sensor_write16(bus, addr, 0x380e, REAR_VTS as u16)?;
    sensor_write(bus, addr, 0x3841, 0x3f)?;
    sensor_write(bus, addr, 0x3846, 0x88)?;
    sensor_write16(bus, addr, 0x4600, 116)?;
    sensor_write(bus, addr, 0x3830, 8)?;
    sensor_write(bus, addr, 0x3836, 2)?;
    sensor_write(bus, addr, 0x3820, 0x00)?;
    sensor_write(bus, addr, 0x3821, 0x61)?;
    sensor_update(bus, addr, 0x5002, 0x04, 0x00)?;
    sensor_write(bus, addr, 0x5901, 0x00)?;
    sensor_write(bus, addr, 0x3814, 3)?;
    sensor_write(bus, addr, 0x3815, 1)?;
    sensor_write(bus, addr, 0x382a, 3)?;
    sensor_write(bus, addr, 0x382b, 1)?;
    // Black level lines and anchors.
    for &(r, v) in &[
        (0x4001u16, 0x04u8), (0x4028, 0), (0x4029, 2), (0x402a, 4), (0x402b, 4), (0x402c, 2), (0x402d, 2), (0x402e, 8), (0x402f, 2),
        (0x4020, 0x01), (0x4021, 0x20), (0x4022, 0x01), (0x4023, 0x9f), (0x4024, 0x03), (0x4025, 0xe0), (0x4026, 0x04), (0x4027, 0x5f),
    ] {
        sensor_write(bus, addr, r, v)?;
    }
    // PLL1 (MIPI 720 MHz PHY clock), RAW10.
    sensor_write(bus, addr, 0x3031, 0x0a)?;
    sensor_write(bus, addr, 0x030a, 0x00)?;
    sensor_write(bus, addr, 0x0300, 0x02)?;
    sensor_write(bus, addr, 0x0301, 0x00)?;
    sensor_write(bus, addr, 0x0302, 75)?;
    sensor_write(bus, addr, 0x0303, 0x00)?;
    sensor_write(bus, addr, 0x0304, 0x03)?;
    sensor_update(bus, addr, 0x3020, 0x08, 0x00)?;
    sensor_write(bus, addr, 0x0305, 0x01)?;
    sensor_write(bus, addr, 0x0306, 0x01)?;
    sensor_update(bus, addr, 0x031e, 0x08, 0x08)?;
    // PLL2 for binning (DAC 360 MHz, SCLK 72 MHz).
    sensor_write(bus, addr, 0x0312, 0x01)?;
    sensor_write(bus, addr, 0x030b, 0x02)?;
    sensor_write(bus, addr, 0x030c, 0x00)?;
    sensor_write(bus, addr, 0x030d, 75)?;
    sensor_write(bus, addr, 0x030f, 0x09)?;
    sensor_write(bus, addr, 0x030e, 0x00)?;
    // SCLK from PLL2.
    sensor_write(bus, addr, 0x3032, 0x80)?;
    sensor_update(bus, addr, 0x3033, 0x02, 0x00)?;
    sensor_write(bus, addr, 0x3106, 0x01)?;
    for &(r, v) in OV8865_BINNING {
        sensor_write(bus, addr, r, v)?;
    }
    Ok(())
}

/// Exposure in lines and gain in 1/16 steps (16 = 1x), as `AutoExposure` gives them.
pub fn rear_set_exposure(bus: u8, addr: u8, lines: u32, gain16: u16) {
    let e = lines.clamp(4, LINES * NIGHT_FRAMES) << 4;
    let vts = ((e >> 4) + 8).max(REAR_VTS) as u16;
    // Longer frames first, so that the exposure never exceeds the frame it is in.
    let _ = sensor_write16(bus, addr, 0x380e, vts);
    let _ = sensor_write(bus, addr, 0x3500, (e >> 16) as u8 & 0x0f);
    let _ = sensor_write(bus, addr, 0x3501, (e >> 8) as u8);
    let _ = sensor_write(bus, addr, 0x3502, e as u8);
    let g = (gain16 as u32 * 8).clamp(128, 2047);
    let _ = sensor_write(bus, addr, 0x3508, (g >> 8) as u8 & 0x1f);
    let _ = sensor_write(bus, addr, 0x3509, g as u8);
}

const OV8865_INIT: &[(u16, u8)] = &[
    (0x3604, 0x04), (0x3602, 0x30), (0x3605, 0x00), (0x3607, 0x20), (0x3608, 0x11), (0x3609, 0x68), (0x360a, 0x40), (0x360c, 0xdd),
    (0x360e, 0x0c), (0x3610, 0x07), (0x3612, 0x86), (0x3613, 0x58), (0x3614, 0x28), (0x3617, 0x40), (0x3618, 0x5a), (0x3619, 0x9b),
    (0x361c, 0x00), (0x361d, 0x60), (0x3631, 0x60), (0x3633, 0x10), (0x3634, 0x10), (0x3635, 0x10), (0x3636, 0x10), (0x3638, 0xff),
    (0x3641, 0x55), (0x3646, 0x86), (0x3647, 0x27), (0x364a, 0x1b),
    (0x3700, 0x24), (0x3701, 0x0c), (0x3702, 0x28), (0x3703, 0x19), (0x3704, 0x14), (0x3705, 0x00), (0x3706, 0x38), (0x3707, 0x04),
    (0x3708, 0x24), (0x3709, 0x40), (0x370a, 0x00), (0x370b, 0xb8), (0x370c, 0x04), (0x3718, 0x12), (0x3719, 0x31), (0x3712, 0x42),
    (0x3714, 0x12), (0x371e, 0x19), (0x371f, 0x40), (0x3720, 0x05), (0x3721, 0x05), (0x3724, 0x02), (0x3725, 0x02), (0x3726, 0x06),
    (0x3728, 0x05), (0x3729, 0x02), (0x372a, 0x03), (0x372b, 0x53), (0x372c, 0xa3), (0x372d, 0x53), (0x372e, 0x06), (0x372f, 0x10),
    (0x3730, 0x01), (0x3731, 0x06), (0x3732, 0x14), (0x3733, 0x10), (0x3734, 0x40), (0x3736, 0x20), (0x373a, 0x02), (0x373b, 0x0c),
    (0x373c, 0x0a), (0x373e, 0x03), (0x3755, 0x40), (0x3758, 0x00), (0x3759, 0x4c), (0x375a, 0x06), (0x375b, 0x13), (0x375c, 0x40),
    (0x375d, 0x02), (0x375e, 0x00), (0x375f, 0x14), (0x3767, 0x1c), (0x3768, 0x04), (0x3769, 0x20), (0x376c, 0xc0), (0x376d, 0xc0),
    (0x376a, 0x08), (0x3761, 0x00), (0x3762, 0x00), (0x3763, 0x00), (0x3766, 0xff), (0x376b, 0x42), (0x3772, 0x23), (0x3773, 0x02),
    (0x3774, 0x16), (0x3775, 0x12), (0x3776, 0x08), (0x37a0, 0x44), (0x37a1, 0x3d), (0x37a2, 0x3d), (0x37a3, 0x01), (0x37a4, 0x00),
    (0x37a5, 0x08), (0x37a6, 0x00), (0x37a7, 0x44), (0x37a8, 0x58), (0x37a9, 0x58), (0x3760, 0x00), (0x376f, 0x01), (0x37aa, 0x44),
    (0x37ab, 0x2e), (0x37ac, 0x2e), (0x37ad, 0x33), (0x37ae, 0x0d), (0x37af, 0x0d), (0x37b0, 0x00), (0x37b1, 0x00), (0x37b2, 0x00),
    (0x37b3, 0x42), (0x37b4, 0x42), (0x37b5, 0x33), (0x37b6, 0x00), (0x37b7, 0x00), (0x37b8, 0x00), (0x37b9, 0xff),
    (0x4503, 0x10),
];

const OV8865_BINNING: &[(u16, u8)] = &[
    (0x3700, 0x24), (0x3701, 0x0c), (0x3702, 0x28), (0x3703, 0x19), (0x3704, 0x14), (0x3706, 0x38), (0x3707, 0x04), (0x3708, 0x24),
    (0x3709, 0x40), (0x370a, 0x00), (0x370b, 0xb8), (0x370c, 0x04), (0x3718, 0x12), (0x3712, 0x42), (0x371e, 0x19), (0x371f, 0x40),
    (0x3720, 0x05), (0x3721, 0x05), (0x3724, 0x02), (0x3725, 0x02), (0x3726, 0x06), (0x3728, 0x05), (0x3729, 0x02), (0x372a, 0x03),
    (0x372b, 0x53), (0x372c, 0xa3), (0x372d, 0x53), (0x372e, 0x06), (0x372f, 0x10), (0x3730, 0x01), (0x3731, 0x06), (0x3732, 0x14),
    (0x3736, 0x20), (0x373a, 0x02), (0x373b, 0x0c), (0x373c, 0x0a), (0x373e, 0x03), (0x375a, 0x06), (0x375b, 0x13), (0x375d, 0x02),
    (0x375f, 0x14), (0x3767, 0x1c), (0x3772, 0x23), (0x3773, 0x02), (0x3774, 0x16), (0x3775, 0x12), (0x3776, 0x08), (0x37a0, 0x44),
    (0x37a1, 0x3d), (0x37a2, 0x3d), (0x37a3, 0x01), (0x37a5, 0x08), (0x37a7, 0x44), (0x37a8, 0x58), (0x37a9, 0x58), (0x37aa, 0x44),
    (0x37ab, 0x2e), (0x37ac, 0x2e), (0x37ad, 0x33), (0x37ae, 0x0d), (0x37af, 0x0d), (0x37b3, 0x42), (0x37b4, 0x42), (0x37b5, 0x33),
    (0x3f08, 0x0b), // PSRAM
    (0x4500, 0x40), // ADC sync
];

const OV5693_GLOBAL: &[(u16, u8)] = &[
    (0x3016, 0xf0),
    (0x3017, 0xf0),
    (0x3018, 0xf0),
    (0x3022, 0x01),
    (0x3028, 0x44),
    (0x3098, 0x02),
    (0x3099, 0x19),
    (0x309a, 0x02),
    (0x309b, 0x01),
    (0x309c, 0x00),
    (0x30a0, 0xd2),
    (0x30a2, 0x01),
    (0x30b2, 0x00),
    (0x30b3, 0x83),
    (0x30b4, 0x03),
    (0x30b5, 0x04),
    (0x30b6, 0x01),
    (0x3080, 0x01),
    (0x3104, 0x21),
    (0x3106, 0x00),
    (0x3406, 0x01),
    (0x3503, 0x07),
    (0x350b, 0x40),
    (0x3601, 0x0a),
    (0x3602, 0x38),
    (0x3612, 0x80),
    (0x3620, 0x54),
    (0x3621, 0xc7),
    (0x3622, 0x0f),
    (0x3625, 0x10),
    (0x3630, 0x55),
    (0x3631, 0xf4),
    (0x3632, 0x00),
    (0x3633, 0x34),
    (0x3634, 0x02),
    (0x364d, 0x0d),
    (0x364f, 0xdd),
    (0x3660, 0x04),
    (0x3662, 0x10),
    (0x3663, 0xf1),
    (0x3665, 0x00),
    (0x3666, 0x20),
    (0x3667, 0x00),
    (0x366a, 0x80),
    (0x3680, 0xe0),
    (0x3681, 0x00),
    (0x3700, 0x42),
    (0x3701, 0x14),
    (0x3702, 0xa0),
    (0x3703, 0xd8),
    (0x3704, 0x78),
    (0x3705, 0x02),
    (0x370a, 0x00),
    (0x370b, 0x20),
    (0x370c, 0x0c),
    (0x370d, 0x11),
    (0x370e, 0x00),
    (0x370f, 0x40),
    (0x3710, 0x00),
    (0x371a, 0x1c),
    (0x371b, 0x05),
    (0x371c, 0x01),
    (0x371e, 0xa1),
    (0x371f, 0x0c),
    (0x3721, 0x00),
    (0x3724, 0x10),
    (0x3726, 0x00),
    (0x372a, 0x01),
    (0x3730, 0x10),
    (0x3738, 0x22),
    (0x3739, 0xe5),
    (0x373a, 0x50),
    (0x373b, 0x02),
    (0x373c, 0x41),
    (0x373f, 0x02),
    (0x3740, 0x42),
    (0x3741, 0x02),
    (0x3742, 0x18),
    (0x3743, 0x01),
    (0x3744, 0x02),
    (0x3747, 0x10),
    (0x374c, 0x04),
    (0x3751, 0xf0),
    (0x3752, 0x00),
    (0x3753, 0x00),
    (0x3754, 0xc0),
    (0x3755, 0x00),
    (0x3756, 0x1a),
    (0x3758, 0x00),
    (0x3759, 0x0f),
    (0x376b, 0x44),
    (0x375c, 0x04),
    (0x3774, 0x10),
    (0x3776, 0x00),
    (0x377f, 0x08),
    (0x3780, 0x22),
    (0x3781, 0x0c),
    (0x3784, 0x2c),
    (0x3785, 0x1e),
    (0x378f, 0xf5),
    (0x3791, 0xb0),
    (0x3795, 0x00),
    (0x3796, 0x64),
    (0x3797, 0x11),
    (0x3798, 0x30),
    (0x3799, 0x41),
    (0x379a, 0x07),
    (0x379b, 0xb0),
    (0x379c, 0x0c),
    (0x3a04, 0x06),
    (0x3a05, 0x14),
    (0x3e07, 0x20),
    (0x4000, 0x08),
    (0x4001, 0x04),
    (0x4004, 0x08),
    (0x4006, 0x20),
    (0x4008, 0x24),
    (0x4009, 0x10),
    (0x4058, 0x00),
    (0x4101, 0xb2),
    (0x4307, 0x31),
    (0x4511, 0x05),
    (0x4512, 0x01),
    (0x481f, 0x30),
    (0x4826, 0x2c),
    (0x4d02, 0xfd),
    (0x4d03, 0xf5),
    (0x4d04, 0x0c),
    (0x4d05, 0xcc),
    (0x4837, 0x0a),
    (0x5003, 0x20),
    (0x5013, 0x00),
    (0x5842, 0x01),
    (0x5843, 0x2b),
    (0x5844, 0x01),
    (0x5845, 0x92),
    (0x5846, 0x01),
    (0x5847, 0x8f),
    (0x5848, 0x01),
    (0x5849, 0x0c),
    (0x5e10, 0x0c),
    (0x3820, 0x00),
    (0x3821, 0x1e),
    (0x5041, 0x14),
];

fn sensor_write16(bus: u8, addr: u8, reg: u16, val: u16) -> Result<(), Text> {
    sensor_write(bus, addr, reg, (val >> 8) as u8)?;
    sensor_write(bus, addr, reg + 1, val as u8)
}

/// Program the OV5693 for 1296x972 RAW10 (BGGR) at up to 60 fps; streaming stays off.
pub fn ov5693_setup(bus: u8, addr: u8, exposure: u32, gain: u16, test_bars: bool) -> Result<(), Text> {
    sensor_write(bus, addr, 0x0103, 0x01)?; // software reset
    pause(5_000);
    for &(r, v) in OV5693_GLOBAL {
        sensor_write(bus, addr, r, v)?;
    }
    // Mode: crop 16,6 2592x1944, output 1296x972, 2x2 binning.
    sensor_write16(bus, addr, 0x3800, 16)?;
    sensor_write16(bus, addr, 0x3810, 0)?;
    sensor_write16(bus, addr, 0x3808, WIDTH as u16)?;
    sensor_write16(bus, addr, 0x3804, 16 + 2592)?;
    sensor_write16(bus, addr, 0x380c, 2688)?;
    sensor_write16(bus, addr, 0x3802, 6)?;
    sensor_write16(bus, addr, 0x3812, 0)?;
    sensor_write16(bus, addr, 0x380a, HEIGHT as u16)?;
    sensor_write16(bus, addr, 0x3806, 6 + 1944)?;
    sensor_write(bus, addr, 0x3814, 0x31)?;
    sensor_write(bus, addr, 0x3815, 0x31)?;
    let mut f = [0u8; 1];
    sensor_read(bus, addr, 0x3820, &mut f)?;
    sensor_write(bus, addr, 0x3820, (f[0] | 0x01) & !0x42)?; // vertical binning, no flip
    sensor_read(bus, addr, 0x3821, &mut f)?;
    sensor_write(bus, addr, 0x3821, (f[0] | 0x01) & !0x86)?; // horizontal binning, no mirror/HDR
    // Frame length, exposure (lines, in 1/16 units), analog and digital gain.
    sensor_write16(bus, addr, 0x380e, VTS)?;
    let e = exposure.min(VTS as u32 - 8) << 4;
    sensor_write(bus, addr, 0x3500, (e >> 16) as u8)?;
    sensor_write(bus, addr, 0x3501, (e >> 8) as u8)?;
    sensor_write(bus, addr, 0x3502, e as u8)?;
    sensor_write16(bus, addr, 0x350a, (gain.clamp(1, 127)) << 4)?;
    for r in [0x3400, 0x3402, 0x3404] {
        sensor_write16(bus, addr, r, 1024)?;
    }
    sensor_write(bus, addr, 0x5e00, if test_bars { 0x80 } else { 0x00 })?;
    sensor_write(bus, addr, 0x0100, 0x00)
}

/// Write exposure (lines) and gain (16 = 1x) while streaming. An exposure longer than
/// the usual frame makes the frames longer (fewer a second).
pub fn set_exposure(bus: u8, addr: u8, exposure: u32, gain: u16) {
    let e = exposure.clamp(4, LINES * NIGHT_FRAMES) << 4;
    let _ = sensor_write(bus, addr, 0x3208, 0x00); // group hold start
    let _ = sensor_write16(bus, addr, 0x380e, ((e >> 4) + 8).max(VTS as u32) as u16);
    let _ = sensor_write(bus, addr, 0x3500, (e >> 16) as u8);
    let _ = sensor_write(bus, addr, 0x3501, (e >> 8) as u8);
    let _ = sensor_write(bus, addr, 0x3502, e as u8);
    let _ = sensor_write16(bus, addr, 0x350a, gain.clamp(16, 127) << 4);
    let _ = sensor_write(bus, addr, 0x3208, 0x10); // group hold end
    let _ = sensor_write(bus, addr, 0x3208, 0xa0); // launch
}

const OV7251_VGA: &[(u16, u8)] = &[
    (0x3005, 0x00),
    (0x3012, 0xc0),
    (0x3013, 0xd2),
    (0x3014, 0x04),
    (0x3016, 0xf0),
    (0x3017, 0xf0),
    (0x3018, 0xf0),
    (0x301a, 0xf0),
    (0x301b, 0xf0),
    (0x301c, 0xf0),
    (0x3023, 0x05),
    (0x3037, 0xf0),
    (0x3106, 0xda),
    (0x3503, 0x07),
    (0x3509, 0x10),
    (0x3600, 0x1c),
    (0x3602, 0x62),
    (0x3620, 0xb7),
    (0x3622, 0x04),
    (0x3626, 0x21),
    (0x3627, 0x30),
    (0x3630, 0x44),
    (0x3631, 0x35),
    (0x3634, 0x60),
    (0x3636, 0x00),
    (0x3662, 0x01),
    (0x3663, 0x70),
    (0x3664, 0x50),
    (0x3666, 0x0a),
    (0x3669, 0x1a),
    (0x366a, 0x00),
    (0x366b, 0x50),
    (0x3673, 0x01),
    (0x3674, 0xff),
    (0x3675, 0x03),
    (0x3705, 0xc1),
    (0x3709, 0x40),
    (0x373c, 0x08),
    (0x3742, 0x00),
    (0x3757, 0xb3),
    (0x3788, 0x00),
    (0x37a8, 0x01),
    (0x37a9, 0xc0),
    (0x3800, 0x00),
    (0x3801, 0x04),
    (0x3802, 0x00),
    (0x3803, 0x04),
    (0x3804, 0x02),
    (0x3805, 0x8b),
    (0x3806, 0x01),
    (0x3807, 0xeb),
    (0x3808, 0x02),
    (0x3809, 0x80),
    (0x380a, 0x01),
    (0x380b, 0xe0),
    (0x380c, 0x03),
    (0x380d, 0xa0),
    (0x380e, 0x06),
    (0x380f, 0xbc),
    (0x3810, 0x00),
    (0x3811, 0x04),
    (0x3812, 0x00),
    (0x3813, 0x05),
    (0x3814, 0x11),
    (0x3815, 0x11),
    (0x3820, 0x40),
    (0x3821, 0x00),
    (0x382f, 0x0e),
    (0x3832, 0x00),
    (0x3833, 0x05),
    (0x3834, 0x00),
    (0x3835, 0x0c),
    (0x3837, 0x00),
    (0x3b80, 0x00),
    (0x3b81, 0xa5),
    (0x3b82, 0x10),
    (0x3b83, 0x00),
    (0x3b84, 0x08),
    (0x3b85, 0x00),
    (0x3b86, 0x01),
    (0x3b87, 0x00),
    (0x3b88, 0x00),
    (0x3b89, 0x00),
    (0x3b8a, 0x00),
    (0x3b8b, 0x05),
    (0x3b8c, 0x00),
    (0x3b8d, 0x00),
    (0x3b8e, 0x00),
    (0x3b8f, 0x1a),
    (0x3b94, 0x05),
    (0x3b95, 0xf2),
    (0x3b96, 0x40),
    (0x3c00, 0x89),
    (0x3c01, 0x63),
    (0x3c02, 0x01),
    (0x3c03, 0x00),
    (0x3c04, 0x00),
    (0x3c05, 0x03),
    (0x3c06, 0x00),
    (0x3c07, 0x06),
    (0x3c0c, 0x01),
    (0x3c0d, 0xd0),
    (0x3c0e, 0x02),
    (0x3c0f, 0x0a),
    (0x4001, 0x42),
    (0x4004, 0x04),
    (0x4005, 0x00),
    (0x404e, 0x01),
    (0x4300, 0xff),
    (0x4301, 0x00),
    (0x4315, 0x00),
    (0x4501, 0x48),
    (0x4600, 0x00),
    (0x4601, 0x4e),
    (0x4801, 0x0f),
    (0x4806, 0x0f),
    (0x4819, 0xaa),
    (0x4823, 0x3e),
    (0x4837, 0x19),
    (0x4a0d, 0x00),
    (0x4a47, 0x7f),
    (0x4a49, 0xf0),
    (0x4a4b, 0x30),
    (0x5000, 0x85),
    (0x5001, 0x80),
];

pub fn ov7251_exposure(bus: u8, addr: u8, lines: u32, gain: u16) -> Result<(), Text> {
    let e = lines.clamp(1, IR_VTS - 20) << 4;
    sensor_write(bus, addr, 0x3500, (e >> 16) as u8 & 0x0f)?;
    sensor_write(bus, addr, 0x3501, (e >> 8) as u8)?;
    sensor_write(bus, addr, 0x3502, e as u8)?;
    let g = gain.clamp(16, 1023);
    sensor_write(bus, addr, 0x350a, (g >> 8) as u8 & 0x03)?;
    sensor_write(bus, addr, 0x350b, g as u8)
}

/// Program the OV7251 for 640x480 at 30 fps; streaming stays off.
pub fn ov7251_setup(bus: u8, addr: u8, lines: u32, gain: u16, test: bool) -> Result<(), Text> {
    sensor_write(bus, addr, 0x0103, 0x01)?; // software reset
    pause(5_000);
    sensor_write(bus, addr, 0x303b, 0x02)?;
    // PLL1 (319.2 MHz link) and PLL2 for a 19.2 MHz input clock.
    for (r, v) in [(0x30b4, 0x01), (0x30b3, 0x85), (0x30b1, 0x04), (0x30b0, 0x0a), (0x30b5, 0x05),
                   (0x3098, 0x04), (0x3099, 0x32), (0x309d, 0x00), (0x309a, 0x05), (0x309b, 0x04)] {
        sensor_write(bus, addr, r, v)?;
    }
    for &(r, v) in OV7251_VGA {
        sensor_write(bus, addr, r, v)?;
    }
    ov7251_exposure(bus, addr, lines, gain)?;
    sensor_write(bus, addr, 0x5e00, if test { 0x80 } else { 0x00 })?;
    sensor_write(bus, addr, 0x0100, 0x00)
}
