//! VioletOS phones over USB, through the part of libusb-1.0 that the tools here use. The tests put
//! a pretend phone in libusb's place (tools/fake_usb/fake_phone.rs, `--cfg fake_phone`).
#![allow(dead_code)]
use std::ffi::{c_char, c_int, c_uchar, c_uint, c_void, CStr};
use std::fmt;
use std::marker::PhantomData;
use std::ptr::{null, null_mut};
use std::time::Duration;
#[cfg(fake_phone)]
extern crate fake_phone;

/// libusb's own layouts.
#[repr(C)]
#[derive(Default)]
pub struct DeviceDescriptor {
    pub length: u8,
    pub kind: u8,
    pub usb: u16,
    pub class: [u8; 3],
    pub packet: u8,
    pub vendor: u16,
    pub product: u16,
    pub release: u16,
    pub manufacturer_name: u8,
    pub product_name: u8,
    pub serial_name: u8,
    pub configurations: u8,
}
#[repr(C)]
pub struct EndpointDescriptor {
    pub length: u8,
    pub kind: u8,
    pub address: u8,
    pub attributes: u8,
    pub packet: u16,
    pub others: [u8; 3],
    pub extra: *const c_uchar,
    pub extra_length: c_int,
}
#[repr(C)]
pub struct InterfaceDescriptor {
    pub length: u8,
    pub kind: u8,
    pub number: u8,
    pub setting: u8,
    pub endpoints: u8,
    pub class: [u8; 3],
    pub name: u8,
    pub endpoint: *const EndpointDescriptor,
    pub extra: *const c_uchar,
    pub extra_length: c_int,
}
#[repr(C)]
pub struct Interface {
    pub settings: *const InterfaceDescriptor,
    pub count: c_int,
}
#[repr(C)]
pub struct ConfigDescriptor {
    pub length: u8,
    pub kind: u8,
    pub total: u16,
    pub interfaces: u8,
    pub value: u8,
    pub name: u8,
    pub attributes: u8,
    pub power: u8,
    pub interface: *const Interface,
    pub extra: *const c_uchar,
    pub extra_length: c_int,
}

extern "C" {
    fn libusb_init(context: *mut *mut c_void) -> c_int;
    fn libusb_exit(context: *mut c_void);
    fn libusb_get_device_list(context: *mut c_void, list: *mut *const *const c_void) -> isize;
    fn libusb_free_device_list(list: *const *const c_void, unreference: c_int);
    fn libusb_get_device_descriptor(device: *const c_void, out: *mut DeviceDescriptor) -> c_int;
    fn libusb_get_bus_number(device: *const c_void) -> u8;
    fn libusb_get_port_numbers(device: *const c_void, ports: *mut u8, room: c_int) -> c_int;
    fn libusb_open(device: *const c_void, handle: *mut *mut c_void) -> c_int;
    fn libusb_close(handle: *mut c_void);
    fn libusb_get_device(handle: *mut c_void) -> *const c_void;
    fn libusb_get_string_descriptor_ascii(handle: *mut c_void, name: u8, out: *mut c_uchar, room: c_int) -> c_int;
    fn libusb_get_configuration(handle: *mut c_void, configuration: *mut c_int) -> c_int;
    fn libusb_set_configuration(handle: *mut c_void, configuration: c_int) -> c_int;
    fn libusb_get_active_config_descriptor(device: *const c_void, out: *mut *const ConfigDescriptor) -> c_int;
    fn libusb_free_config_descriptor(configuration: *const ConfigDescriptor);
    fn libusb_claim_interface(handle: *mut c_void, interface: c_int) -> c_int;
    fn libusb_release_interface(handle: *mut c_void, interface: c_int) -> c_int;
    fn libusb_control_transfer(
        handle: *mut c_void, kind: u8, request: u8, value: u16, index: u16, data: *mut c_uchar, length: u16, timeout: c_uint,
    ) -> c_int;
    fn libusb_bulk_transfer(
        handle: *mut c_void, endpoint: c_uchar, data: *mut c_uchar, length: c_int, sent: *mut c_int, timeout: c_uint,
    ) -> c_int;
    fn libusb_error_name(error: c_int) -> *const c_char;
}

/// One of libusb's errors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Error(pub c_int);
impl Error {
    pub const IO: Error = Error(-1);
    pub const INVALID: Error = Error(-2);
    pub const TIMEOUT: Error = Error(-7);
    /// The phone refused the request.
    pub const REFUSED: Error = Error(-9);
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // SAFETY: libusb has a constant text for every number.
        f.write_str(&unsafe { CStr::from_ptr(libusb_error_name(self.0)) }.to_string_lossy())
    }
}
fn checked(result: c_int) -> Result<usize, Error> {
    usize::try_from(result).map_err(|_| Error(result))
}

/// Waits, by the pretend phone's clock where there is one.
pub fn pause(time: Duration) {
    #[cfg(fake_phone)]
    {
        extern "C" {
            fn fake_usleep(us: c_uint) -> c_int;
        }
        // SAFETY: a plain function.
        unsafe { fake_usleep(time.as_micros() as c_uint) };
    }
    #[cfg(not(fake_phone))]
    std::thread::sleep(time);
}

pub struct Usb(*mut c_void);
impl Usb {
    pub fn new() -> Result<Usb, Error> {
        let mut context = null_mut();
        // SAFETY: `context` takes the new context.
        checked(unsafe { libusb_init(&mut context) }).map(|_| Usb(context))
    }
    /// What is connected now.
    pub fn devices(&self) -> Devices<'_> {
        let mut list = null();
        // SAFETY: `list` takes the new list, which is as long as the answer says.
        let count = unsafe { libusb_get_device_list(self.0, &mut list) };
        Devices { list, count: count.max(0) as usize, usb: PhantomData }
    }
}
impl Drop for Usb {
    fn drop(&mut self) {
        // SAFETY: everything of this context borrows it, so it is all gone.
        unsafe { libusb_exit(self.0) }
    }
}

pub struct Devices<'u> {
    list: *const *const c_void,
    count: usize,
    usb: PhantomData<&'u Usb>,
}
impl<'u> Devices<'u> {
    /// Those with the number that all VioletOS phones (and other projects' devices) have.
    pub fn phones(&self) -> impl Iterator<Item = Device<'_, 'u>> {
        // SAFETY: the list has `count` devices until `drop`.
        let all = (0..self.count).map(|i| unsafe { *self.list.add(i) });
        all.filter_map(|device| {
            let mut about = DeviceDescriptor::default();
            // SAFETY: `about` has libusb's layout.
            let known = unsafe { libusb_get_device_descriptor(device, &mut about) } == 0;
            (known && (about.vendor, about.product) == (0x1209, 1)).then_some(Device { device, name: about.product_name, of: PhantomData })
        })
    }
}
impl Drop for Devices<'_> {
    fn drop(&mut self) {
        if !self.list.is_null() {
            // SAFETY: libusb made it, and no `Device` is left. A `Phone` holds its own device.
            unsafe { libusb_free_device_list(self.list, 1) }
        }
    }
}

/// Where a phone is connected.
#[derive(Clone, PartialEq, Debug)]
pub struct Place {
    /// macOS's number for it: the bus, then four bits for each port.
    pub location: u32,
    /// The same as BUS-PORT.PORT...
    pub port: String,
}

pub struct Device<'d, 'u> {
    device: *const c_void,
    name: u8,
    of: PhantomData<&'d Devices<'u>>,
}
impl<'u> Device<'_, 'u> {
    pub fn place(&self) -> Place {
        let mut ports = [0; 8];
        // SAFETY: the list holds the device; `ports` is as long as said.
        let (bus, n) = unsafe { (libusb_get_bus_number(self.device), libusb_get_port_numbers(self.device, ports.as_mut_ptr(), 8)) };
        place(bus, &ports[..n.clamp(0, 8) as usize])
    }
    pub fn open(&self) -> Result<Phone<'u>, Error> {
        let mut handle = null_mut();
        // SAFETY: the list holds the device; `handle` takes the new handle.
        checked(unsafe { libusb_open(self.device, &mut handle) })?;
        Ok(Phone { handle, name: self.name, claimed: false, of: PhantomData })
    }
    /// Open, if this is the product `name`.
    pub fn open_as(&self, name: &str) -> Option<Phone<'u>> {
        self.open().ok().filter(|phone| phone.product() == name.as_bytes())
    }
}
fn place(bus: u8, ports: &[u8]) -> Place {
    let mut place = Place { location: (bus as u32) << 24, port: bus.to_string() };
    for (i, port) in ports.iter().enumerate() {
        if i < 6 {
            place.location |= (*port as u32 & 15) << (20 - 4 * i);
        }
        place.port += &format!("{}{port}", if i == 0 { '-' } else { '.' });
    }
    place
}

/// A phone that is open.
pub struct Phone<'u> {
    handle: *mut c_void,
    name: u8,
    claimed: bool,
    of: PhantomData<&'u Usb>,
}
impl Phone<'_> {
    pub fn product(&self) -> Vec<u8> {
        let mut name = [0; 128];
        // SAFETY: `name` is as long as said.
        let n = unsafe { libusb_get_string_descriptor_ascii(self.handle, self.name, name.as_mut_ptr(), 128) };
        name[..n.clamp(0, 128) as usize].to_vec()
    }
    /// Read: how many bytes came.
    pub fn read(&self, request: u8, value: u16, index: u16, data: &mut [u8], ms: u32) -> Result<usize, Error> {
        let length = u16::try_from(data.len()).map_err(|_| Error::INVALID)?;
        // SAFETY: `data` is as long as said, and may be written.
        checked(unsafe { libusb_control_transfer(self.handle, 0xc0, request, value, index, data.as_mut_ptr(), length, ms) })
    }
    /// Write all of `data`, which may be nothing.
    pub fn write(&self, request: u8, value: u16, index: u16, data: &[u8], ms: u32) -> Result<(), Error> {
        let length = u16::try_from(data.len()).map_err(|_| Error::INVALID)?;
        // SAFETY: `data` is as long as said, and libusb only reads it for a write.
        let sent = checked(unsafe { libusb_control_transfer(self.handle, 0x40, request, value, index, data.as_ptr().cast_mut(), length, ms) })?;
        if sent == data.len() { Ok(()) } else { Err(Error::IO) }
    }
    /// Take the endpoint for large writes, where the phone has one.
    pub fn claim(&mut self) -> bool {
        // SAFETY: the handle is open, and the descriptor is libusb's until it is freed below.
        unsafe {
            // macOS leaves a device without a class unconfigured: choosing the configuration also
            // starts the endpoint.
            let mut active = 0;
            if libusb_get_configuration(self.handle, &mut active) == 0 && active != 1 {
                libusb_set_configuration(self.handle, 1);
            }
            let mut about = null();
            if libusb_get_active_config_descriptor(libusb_get_device(self.handle), &mut about) != 0 {
                return false;
            }
            let interface = ((*about).interfaces != 0).then(|| &*(*about).interface).filter(|interface| interface.count > 0);
            let there = interface.is_some_and(|interface| {
                let setting = &*interface.settings;
                (0..setting.endpoints as usize).any(|i| {
                    let endpoint = &*setting.endpoint.add(i);
                    endpoint.address == 1 && endpoint.attributes & 3 == 2
                })
            });
            libusb_free_config_descriptor(about);
            self.claimed = there && libusb_claim_interface(self.handle, 0) == 0;
        }
        self.claimed
    }
    /// A large write on the endpoint that `claim` took: the error, and how much went.
    pub fn bulk(&self, data: &[u8], ms: u32) -> Result<(), (Error, usize)> {
        let mut sent = 0;
        // SAFETY: `data` is as long as said, and libusb only reads it for a write.
        let result = unsafe { libusb_bulk_transfer(self.handle, 1, data.as_ptr().cast_mut(), data.len() as c_int, &mut sent, ms) };
        match result {
            0 if sent as usize == data.len() => Ok(()),
            0 => Err((Error::IO, sent as usize)),
            _ => Err((Error(result), sent as usize)),
        }
    }
}
impl Drop for Phone<'_> {
    fn drop(&mut self) {
        // SAFETY: the handle is open, and nobody uses it after this.
        unsafe {
            if self.claimed {
                libusb_release_interface(self.handle, 0);
            }
            libusb_close(self.handle);
        }
    }
}

/// When nobody reads the output any more (`| head`), the tool ends quietly, as others do.
pub fn end_with_the_reader() {
    extern "C" {
        fn signal(which: c_int, action: usize) -> usize;
    }
    // SAFETY: 13 is SIGPIPE and 0 its usual action.
    unsafe { signal(13, 0) };
}
/// A number as people write it: 12, 0x1f.
pub fn number(text: &str) -> Option<u32> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}
pub fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
/// To standard output, whose reader may have gone.
pub fn put(bytes: &[u8]) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    out.write_all(bytes).and_then(|_| out.flush()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_as_macos_and_people_name_them() {
        assert_eq!(place(4, &[1]), Place { location: 0x0410_0000, port: "4-1".into() });
        assert_eq!(place(20, &[1, 2, 15]), Place { location: 0x1412_f000, port: "20-1.2.15".into() });
        assert_eq!(place(1, &[1, 2, 3, 4, 5, 6, 7]).location, 0x0112_3456);
        assert_eq!(place(1, &[1, 2, 3, 4, 5, 6, 7]).port, "1-1.2.3.4.5.6.7");
        assert_eq!(place(3, &[]).port, "3");
    }
    #[test]
    fn numbers() {
        assert_eq!([number("12"), number("0x04100000"), number("0"), number("4294967295")], [Some(12), Some(0x0410_0000), Some(0), Some(!0)]);
        assert_eq!([number(""), number("0x"), number("12a"), number("-1"), number("4294967296")], [None; 5]);
    }
}
