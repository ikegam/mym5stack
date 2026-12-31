//! A network interface of ESP-IDF's own IP stack, lwIP, whose packets go to and
//! come from this program, like a TUN interface on Linux. Frames have the 4
//! bytes of flags and ethertype in front, as pipeattach wants them.

use core::ffi::{c_char, c_void};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};

use anyhow::ensure;
use esp_idf_svc::sys::{self, err_t, ip4_addr_t, ip6_addr_t, netif, pbuf};

// Missing in the generated bindings.
extern "C" {
    fn tcpip_input(p: *mut pbuf, inp: *mut netif) -> err_t;
    fn tcpip_callback(function: extern "C" fn(*mut c_void), ctx: *mut c_void) -> err_t;
}

const OK: err_t = 0;
const OUT_OF_MEMORY: err_t = -1;
/// NETIF_FLAG_BROADCAST and NETIF_FLAG_LINK_UP.
const FLAGS: u8 = 0x02 | 0x04;
/// IP6_ADDR_PREFERRED: usable at once, without asking around on the air.
const PREFERRED: u8 = 0x30;
const IPV4: [u8; 4] = [0, 0, 8, 0];
const IPV6: [u8; 4] = [0, 0, 0x86, 0xdd];

struct Setup {
    netif: netif,
    address: Ipv4Addr,
    address6: Ipv6Addr,
    mtu: u16,
    out: SyncSender<Vec<u8>>,
}

pub struct Tun {
    netif: *mut netif,
    out: Receiver<Vec<u8>>,
}

impl Tun {
    /// A /24, and a /64 of IPv6. `queue`: so many packets wait to be sent, and
    /// more are dropped. Lives until the next restart.
    pub fn new(address: Ipv4Addr, address6: Ipv6Addr, mtu: u16, queue: usize) -> anyhow::Result<Self> {
        sys::esp!(unsafe { sys::esp_netif_init() })?; // starts lwIP
        let (tx, out) = sync_channel(queue);
        let setup = Box::leak(Box::new(Setup { netif: Default::default(), address, address6, mtu, out: tx }));
        let netif = &raw mut setup.netif;
        // Interfaces may only be changed by lwIP's own thread.
        let sent = unsafe { tcpip_callback(add, (setup as *mut Setup).cast()) };
        ensure!(sent == OK, "lwip: {sent}");
        Ok(Self { netif, out })
    }

    /// The next frame from the IP stack.
    pub fn read(&self) -> Option<Vec<u8>> {
        self.out.try_recv().ok()
    }

    /// Hands a frame to the IP stack. Dropped if that has no room.
    pub fn write(&self, frame: &[u8]) {
        let Some(packet) = frame.get(IPV4.len()..).filter(|p| !p.is_empty()) else { return };
        unsafe {
            let p = sys::pbuf_alloc(sys::pbuf_layer_PBUF_RAW, packet.len() as u16, sys::pbuf_type_PBUF_RAM);
            if p.is_null() {
                return log::warn!("lwip: no memory");
            }
            sys::pbuf_take(p, packet.as_ptr().cast(), packet.len() as u16);
            if tcpip_input(p, self.netif) != OK {
                sys::pbuf_free(p);
            }
        }
    }
}

extern "C" fn add(setup: *mut c_void) {
    let setup = setup.cast::<Setup>();
    unsafe {
        let v4 = |a: [u8; 4]| ip4_addr_t { addr: u32::from_ne_bytes(a) };
        let (address, mask, none) = (v4((*setup).address.octets()), v4([255, 255, 255, 0]), v4([0; 4]));
        let netif = &raw mut (*setup).netif;
        if sys::netif_add(netif, &address, &mask, &none, setup.cast(), Some(init), Some(tcpip_input)).is_null() {
            return log::error!("lwip: no interface");
        }
        // ESP-IDF drops all IPv6 if there is no link-local address.
        let mut local = (*setup).address6.octets();
        local[..8].copy_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0]);
        for octets in [local, (*setup).address6.octets()] {
            let mut address6 = ip6_addr_t::default();
            for (word, b) in address6.addr.iter_mut().zip(octets.chunks(4)) {
                *word = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
            }
            let mut index = 0i8;
            if sys::netif_add_ip6_address(netif, &address6, &mut index) == OK {
                sys::netif_ip6_addr_set_state(netif, index, PREFERRED);
            }
        }
        sys::netif_set_default(netif);
        sys::netif_set_up(netif);
    }
}

unsafe extern "C" fn init(netif: *mut netif) -> err_t {
    let setup = (*netif).state.cast::<Setup>();
    (*netif).name = [b'l' as c_char, b'o' as c_char];
    (*netif).mtu = (*setup).mtu;
    (*netif).mtu6 = 1280; // IPv6 allows no less
    (*netif).flags = FLAGS;
    (*netif).output = Some(output);
    (*netif).output_ip6 = Some(output6);
    OK
}

unsafe extern "C" fn output(netif: *mut netif, p: *mut pbuf, _to: *const ip4_addr_t) -> err_t {
    send(netif, p, IPV4)
}

unsafe extern "C" fn output6(netif: *mut netif, p: *mut pbuf, _to: *const ip6_addr_t) -> err_t {
    send(netif, p, IPV6)
}

unsafe fn send(netif: *mut netif, p: *mut pbuf, front: [u8; 4]) -> err_t {
    let len = (*p).tot_len;
    let mut frame = vec![0; front.len() + len as usize];
    frame[..front.len()].copy_from_slice(&front);
    sys::pbuf_copy_partial(p, frame[front.len()..].as_mut_ptr().cast(), len, 0);
    match (*(*netif).state.cast::<Setup>()).out.try_send(frame) {
        Ok(()) => OK,
        Err(_) => OUT_OF_MEMORY,
    }
}
