//! USB Ethernet adapters that speak the standard CDC Ethernet (ECM) protocol.
//!
//! Most Realtek adapters (RTL8152/8153, used in many USB-C hubs and in Microsoft's
//! own Surface Ethernet adapter) offer an ECM configuration next to their vendor one,
//! and so does QEMU's `usb-net`. Each bulk transfer carries one Ethernet frame.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::xhci::{self, Device, IntIn};

pub struct Nic {
    pub controller: usize,
    #[allow(dead_code)] // kept so the device stays configured
    dev: Device,
    pub rx: IntIn,
    tx: IntIn,
    #[allow(dead_code)]
    pub mac: [u8; 6],
    rxq: VecDeque<Vec<u8>>,
    max_packet_out: usize,
    pub errors: u64,
    pub rx_frames: u64,
    pub tx_frames: u64,
}

impl Nic {
    /// A frame arrived (called from the USB polling thread).
    pub fn received(&mut self, frame: Vec<u8>) {
        if frame.len() < 14 {
            return;
        }
        self.rx_frames += 1;
        if self.rxq.len() >= 256 {
            self.rxq.pop_front();
        }
        self.rxq.push_back(frame);
    }
}

/// Does this device have a CDC Ethernet (ECM) interface?
pub fn is_network(dev: &Device) -> bool {
    dev.interface_classes().iter().any(|i| i.1 == 2 && i.2 == 6)
}

/// The MAC address string index from the ECM functional descriptor.
fn mac_string_index(config: &[u8]) -> Option<u8> {
    let mut i = 0;
    while i + 2 <= config.len() {
        let len = config[i] as usize;
        if len < 2 || i + len > config.len() {
            break;
        }
        let d = &config[i..i + len];
        if d[1] == 0x24 && len >= 4 && d[2] == 0x0F {
            return Some(d[3]);
        }
        i += len;
    }
    None
}

fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let b = s.as_bytes();
    if b.len() < 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (k, m) in mac.iter_mut().enumerate() {
        let hex = core::str::from_utf8(&b[k * 2..k * 2 + 2]).ok()?;
        *m = u8::from_str_radix(hex, 16).ok()?;
    }
    Some(mac)
}

/// Set up the adapter and start the network stack. Returns lines for the USB report.
pub fn start(controller: usize, mut dev: Device) -> Vec<String> {
    let mut out = Vec::new();
    let classes = dev.interface_classes();
    let Some(comm) = classes.iter().find(|i| i.1 == 2 && i.2 == 6).map(|i| i.0) else {
        return out;
    };
    let Some(data) = classes.iter().find(|i| i.1 == 0x0A).map(|i| i.0) else {
        out.push(String::from("network adapter: no data interface"));
        return out;
    };
    let max_packet_out = if dev.speed >= 4 { 1024 } else if dev.speed == 3 { 512 } else { 64 };
    let (vendor, product, name) = (dev.vendor, dev.product, dev.name.clone());
    // The first read is queued and the adapter handed to the polling thread under one
    // lock: a frame that arrived in between had nobody to take it or to queue the next
    // read, and the network stayed deaf until the next start.
    let mac = xhci::with_usb(|u| {
        let c = &mut u.controllers[controller];
        let mac = mac_string_index(&dev.config).map(|i| c.string(&mut dev, i)).and_then(|s| parse_mac(&s));
        let (rx, tx) = c.open_bulk_alt(&mut dev, data, 2048)?;
        // Receive frames for us, broadcasts and multicasts.
        let _ = c.control_transfer(&mut dev, [0x21, 0x43, 0x0E, 0, comm, 0, 0, 0], None);
        let mac = mac.unwrap_or([0x02, 0x53, 0x47, 0x4F, 0x00, 0x01]);
        u.net = Some(Nic { controller, dev, rx, tx, mac, rxq: VecDeque::new(), max_packet_out, errors: 0, rx_frames: 0, tx_frames: 0 });
        Some(mac)
    })
    .flatten();
    let Some(mac) = mac else {
        out.push(format!("network adapter {vendor:04x}:{product:04x}: could not open its data endpoints"));
        return out;
    };
    out.push(format!("network adapter {vendor:04x}:{product:04x} \"{name}\", MAC {}", crate::net::mac_str(&mac)));
    crate::net::start(mac);
    out
}

/// Send one Ethernet frame.
pub fn send(frame: &[u8]) -> Result<(), String> {
    xhci::with_usb(|u| -> Result<(), String> {
        let xhci::Usb { controllers, net, .. } = u;
        let nic = net.as_mut().ok_or_else(|| String::from("no network adapter"))?;
        let mut f = frame.to_vec();
        if f.len() < 60 {
            f.resize(60, 0);
        }
        // A transfer that is an exact multiple of the packet size would need a
        // zero-length packet to end it; one byte of padding is simpler.
        if f.len() % nic.max_packet_out == 0 {
            f.push(0);
        }
        nic.tx_frames += 1;
        controllers[nic.controller].bulk_send(&mut nic.tx, &f)
    })
    .unwrap_or_else(|| Err(String::from("USB not running")))
}

/// Take the next received frame, if any.
pub fn recv() -> Option<Vec<u8>> {
    xhci::with_usb(|u| u.net.as_mut()?.rxq.pop_front()).flatten()
}

/// (frames received, frames sent, receive errors)
pub fn stats() -> Option<(u64, u64, u64)> {
    xhci::with_usb(|u| u.net.as_ref().map(|n| (n.rx_frames, n.tx_frames, n.errors))).flatten()
}
