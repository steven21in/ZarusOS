// SPDX-License-Identifier: GPL-2.0-only
//
//! The system's jobs (camlink.rs), done with the chips.

use crate::camlink::{self, BACK, Exposure, FAILED, FRONT, Format, Frame, INFRARED, NOTHING, OK, One, Start, Wait};
use crate::chips::{self, Wires};
use crate::pretend::{self, Pretend};
use crate::receiver::{Cio2, FBPT_ENTRIES, line_bytes, take_frame};
use crate::sys::{Text, log, now_us, text};

pub struct Driver {
    receiver: Option<Cio2>,
    /// The camera that sends pictures.
    on: Option<On>,
}

struct On {
    start: Start,
    format: Format,
    /// The light's strength, and when the chip was last told (it switches the light off by
    /// itself after some 13 s).
    light: u8,
    told: u64,
    pretend: Option<Pretend>,
}

const LIGHT_AGAIN_US: u64 = 4_000_000;

type Done = Result<Text, Text>;

fn nothing() -> Done {
    Ok(text!(""))
}

fn wires(s: &Start) -> Wires {
    Wires { bus: s.bus as u8, address: s.address as u8, power_bus: s.power_bus as u8, power_address: s.power_address as u8 }
}

fn gain(g: u32) -> u16 {
    g.min(u16::MAX as u32) as u16
}

impl Driver {
    pub const fn new() -> Driver {
        Driver { receiver: None, on: None }
    }

    /// Do a job: how it went, and the answer's bytes or the reason.
    pub fn work(&mut self, kind: u64, data: &[u8]) -> (u8, Text) {
        let done = match kind {
            camlink::START => self.with(Start::read(data), Self::start),
            camlink::FRAME => match Wait::read(data).map(|w| self.frame(&w)) {
                Some(Ok(Some(f))) => Ok(Text::raw(&f.bytes())),
                Some(Ok(None)) => return (NOTHING, self.status()),
                Some(Err(e)) => Err(e),
                None => Err(text!("not a job of this version")),
            },
            camlink::EXPOSE => self.with(Exposure::read(data), Self::expose),
            camlink::LIGHT => self.with(One::read(data), Self::light),
            camlink::FOCUS => self.with(One::read(data), Self::focus),
            camlink::STOP => self.with(Start::read(data), Self::stop),
            _ => Err(text!("no such job: {kind}")),
        };
        match done {
            Ok(t) => (OK, t),
            Err(t) => (FAILED, t),
        }
    }

    fn with<T>(&mut self, data: Option<T>, f: impl FnOnce(&mut Self, &T) -> Done) -> Done {
        match data {
            Some(d) => f(self, &d),
            None => Err(text!("not a job of this version")),
        }
    }

    fn on(&mut self) -> Result<&mut On, Text> {
        self.on.as_mut().ok_or_else(|| text!("no camera is on"))
    }

    fn receiver(&mut self) -> Result<&mut Cio2, Text> {
        if self.receiver.is_none() {
            self.receiver = Some(Cio2::new()?);
        }
        self.receiver.as_mut().ok_or_else(|| text!("no camera receiver"))
    }

    fn start(&mut self, s: &Start) -> Done {
        if s.version != camlink::VERSION {
            return Err(text!("the system speaks version {} with its camera driver, this one is for version {}", s.version, camlink::VERSION));
        }
        if let Some(on) = self.on.take() {
            self.switch_off(&on.start, true);
        }
        let (w, h) = match s.camera {
            FRONT => (chips::WIDTH, chips::HEIGHT),
            INFRARED => (chips::IR_W, chips::IR_H),
            BACK => (chips::REAR_W, chips::REAR_H),
            other => return Err(text!("no camera {other}")),
        };
        let mut format = Format { version: camlink::VERSION, width: w as u32, height: h as u32, line_bytes: line_bytes(w) as u32, focus: 0 };
        let pretend = if s.how & camlink::PRETEND != 0 {
            log(pretend::says());
            let mut p = Pretend::new();
            p.total = s.lines * s.gain;
            format.focus = (s.camera == BACK) as u32;
            Some(p)
        } else {
            match self.switch_on(s) {
                Ok(focus) => format.focus = focus as u32,
                Err(e) => {
                    self.switch_off(s, false);
                    return Err(e);
                }
            }
            None
        };
        self.on = Some(On { start: *s, format, light: 0, told: 0, pretend });
        Ok(Text::raw(&format.bytes()))
    }

    /// Power, the sensor's settings, the receiver, then have the pictures sent. True: the
    /// lens can be moved.
    fn switch_on(&mut self, s: &Start) -> Result<bool, Text> {
        let (w, bus, address) = (wires(s), s.bus as u8, s.address as u8);
        let bars = s.how & camlink::TEST_PICTURE != 0;
        let setup = |e: Text| text!("sensor setup failed: {e}");
        let mut focus = false;
        let link_freq = match s.camera {
            FRONT => {
                chips::ov5693_setup(bus, address, s.lines, gain(s.gain), bars).map_err(setup)?;
                chips::LINK_FREQ
            }
            INFRARED => {
                chips::ir_power(&w)?;
                chips::ov7251_setup(bus, address, s.lines, gain(s.gain), bars).map_err(setup)?;
                chips::IR_LINK_FREQ
            }
            _ => {
                chips::rear_power_on(&w)?;
                chips::ov8865_setup(bus, address).map_err(setup)?;
                chips::rear_set_exposure(bus, address, s.lines, gain(s.gain));
                match chips::vcm_on(bus) {
                    Ok(id) => {
                        log(text!("rear focus motor {id:#04x} ready"));
                        focus = true;
                    }
                    Err(e) => log(text!("rear focus motor: {e} (fixed focus)")),
                }
                chips::REAR_LINK_FREQ
            }
        };
        let c = self.receiver()?;
        c.port = s.port as usize & 3;
        c.link_freq = link_freq;
        c.start(s.lanes.clamp(1, 4));
        chips::stream(bus, address, true);
        Ok(focus)
    }

    /// The other way round. `sent`: it did send pictures, or may have.
    fn switch_off(&mut self, s: &Start, sent: bool) {
        if s.how & camlink::PRETEND != 0 {
            return;
        }
        let w = wires(s);
        if sent {
            chips::stream(w.bus, w.address, false);
            match self.receiver() {
                Ok(c) => {
                    c.port = s.port as usize & 3;
                    c.stop();
                }
                Err(e) => log(e),
            }
        }
        match s.camera {
            INFRARED => chips::tps68470_ir_power_off(w.power_bus, w.power_address),
            BACK => chips::rear_power_off(&w),
            _ => {} // (the system does that)
        }
    }

    fn stop(&mut self, s: &Start) -> Done {
        self.on = None;
        self.switch_off(s, true);
        nothing()
    }

    fn frame(&mut self, w: &Wait) -> Result<Option<Frame>, Text> {
        let Driver { receiver, on } = self;
        let on = on.as_mut().ok_or_else(|| text!("no camera is on"))?;
        if let Some(p) = &mut on.pretend {
            let dark = on.start.camera == INFRARED && on.light == 0;
            let bytes = on.format.line_bytes * on.format.height;
            return Ok(p.frame(&on.format, dark, w.ms)?.map(|piece| Frame { piece: piece as u32, bytes, number: p.number }));
        }
        let c = receiver.as_ref().ok_or_else(|| text!("no camera receiver"))?;
        let mut got = take_frame(c, w.ms as u64);
        // At most a table's worth: a receiver that reports frames without end (seen on the
        // Surface) must not hold us here.
        for _ in 0..if w.newest != 0 && got.is_some() { FBPT_ENTRIES } else { 0 } {
            let Some(newer) = take_frame(c, 0) else { break };
            got = Some(newer);
        }
        if on.light > 0 && now_us() - on.told > LIGHT_AGAIN_US {
            chips::ir_light(on.start.power_bus as u8, on.start.power_address as u8, on.light);
            on.told = now_us();
        }
        Ok(got.map(|(piece, bytes, number)| Frame { piece: piece as u32, bytes, number: number as u32 }))
    }

    fn status(&self) -> Text {
        match &self.receiver {
            Some(c) => c.status(),
            None => text!(""),
        }
    }

    fn expose(&mut self, e: &Exposure) -> Done {
        let on = self.on()?;
        if let Some(p) = &mut on.pretend {
            p.total = e.lines * e.gain;
            return nothing();
        }
        let (bus, address) = (on.start.bus as u8, on.start.address as u8);
        match on.start.camera {
            FRONT => chips::set_exposure(bus, address, e.lines, gain(e.gain)),
            INFRARED => chips::ov7251_exposure(bus, address, e.lines, gain(e.gain))?,
            _ => chips::rear_set_exposure(bus, address, e.lines, gain(e.gain)),
        }
        nothing()
    }

    fn light(&mut self, o: &One) -> Done {
        let on = self.on()?;
        if on.start.camera != INFRARED {
            return Err(text!("this camera has no light"));
        }
        on.light = o.value.min(camlink::LIGHT_MOST) as u8;
        on.told = now_us();
        if on.pretend.is_none() {
            chips::ir_light(on.start.power_bus as u8, on.start.power_address as u8, on.light);
        }
        nothing()
    }

    fn focus(&mut self, o: &One) -> Done {
        let on = self.on()?;
        if on.format.focus == 0 {
            return Err(text!("the lens doesn't move"));
        }
        if on.pretend.is_none() {
            chips::vcm_move(on.start.bus as u8, o.value.min(camlink::FOCUS_MOST) as u16)?;
        }
        nothing()
    }
}
