//! The lab's question and the network test path (docs/metal/README.md, "The boot manager" and "The lab's answer").
//!
//! The manager asks over the network port the firmware's HTTP boot uses (the port in the device path the install's
//! stub was loaded from): DHCP through the DHCPv4 protocol (UEFI 2.10 section 29.2) for a station address, then an
//! HTTP `GET` of the lab's query URL (29.6). On a port that is in a switch's group the manager fetches the boot image
//! itself (`fetch`), because the firmware does not speak LACP. Else the test path starts the firmware's HTTP boot: either `LoadImage` of the
//! port's HTTP boot path with `BootPolicy` set, as a boot manager loads a load-file device (sections 3.1.2 and 24.7),
//! or `BootNext` set to the firmware's HTTP boot option and a reset, whichever `MANAGER.CFG` names; the firmware
//! fetches the boot URL itself either way.
use core::ffi::c_void;
use core::ptr::{null, null_mut};

pub use metal_efi::answer::{parse_answer, Answer, Entry, SlotAction};
use metal_efi::http;
use metal_efi::say;
use metal_efi::slot_store::ImagePages;
use metal_efi::uefi::*;

use crate::clock::Clock;
use crate::options;
use crate::slots::TestPath;

const DHCP_DISCOVER_TIMEOUTS: [u32; 3] = [2, 3, 4];
const DHCP_REQUEST_TIMEOUTS: [u32; 2] = [2, 2];
const HTTP_TIMEOUT_MS: u32 = 4000;
/// What one piece of the boot image may hold, each within the timeout.
const PIECE: usize = 1 << 20;
/// More than any boot image.
const BOOT_IMAGE_MAX: usize = 1 << 30;

/// The handle carrying `binding` on the network port `port` (a whole device path) names, connecting the port's
/// drivers first when the firmware has not.
///
/// # Safety
/// `boot` must be this firmware's boot services.
pub unsafe fn port_handle(boot: &BootServices, port: &[u8], binding: &Guid) -> Result<Handle, Status> {
    if !is_whole_path(port) {
        return Err(INVALID_PARAMETER);
    }
    let mut remaining = port.as_ptr();
    let mut handle = null_mut();
    if (boot.locate_device_path)(binding, &mut remaining, &mut handle) == SUCCESS {
        return Ok(handle);
    }
    let mut remaining = port.as_ptr();
    let mut device = null_mut();
    ok((boot.locate_device_path)(&DEVICE_PATH, &mut remaining, &mut device))?;
    let status = (boot.connect_controller)(device, null(), null(), 1);
    say!("connected the network port's drivers ({:#x})", status);
    let mut remaining = port.as_ptr();
    ok((boot.locate_device_path)(binding, &mut remaining, &mut handle))?;
    Ok(handle)
}

/// This image's own device path, as the firmware's HTTP boot loaded it, copied into `out`; its length.
///
/// # Safety
/// `image` must be this application's handle.
pub unsafe fn own_path(boot: &BootServices, image: Handle, out: &mut [u8]) -> Option<usize> {
    let mut loaded = null_mut();
    (boot.handle_protocol)(image, &LOADED_IMAGE, &mut loaded);
    if loaded.is_null() {
        return None;
    }
    let mut path: *mut c_void = null_mut();
    (boot.handle_protocol)((*loaded.cast::<LoadedImage>()).device_handle, &DEVICE_PATH, &mut path);
    if path.is_null() {
        return None;
    }
    let len = path_length(path.cast())? + END_NODE.len();
    if len > out.len() {
        return None;
    }
    out[..len].copy_from_slice(core::slice::from_raw_parts(path.cast::<u8>(), len));
    Some(len)
}

/// A station address by DHCP on the port, released (stopped) again before it returns.
unsafe fn dhcp(boot: &BootServices, port: Handle, clock: &Clock) -> Result<http::Access, Status> {
    let mut binding = null_mut();
    ok((boot.handle_protocol)(port, &DHCP4_SERVICE_BINDING, &mut binding))?;
    let binding = binding.cast::<ServiceBinding>();
    let mut child = null_mut();
    ok(((*binding).create_child)(binding, &mut child))?;
    let result = (|| {
        let mut protocol = null_mut();
        ok((boot.handle_protocol)(child, &DHCP4, &mut protocol))?;
        let dhcp = protocol.cast::<Dhcp4>();
        let mut discover = DHCP_DISCOVER_TIMEOUTS;
        let mut request = DHCP_REQUEST_TIMEOUTS;
        // Parameter request list: subnet mask, router, DNS servers.
        let mut parameters = Dhcp4PacketOption { op_code: 55, length: 3, data: [1, 3, 6] };
        let mut options = [&mut parameters as *mut Dhcp4PacketOption];
        let config = Dhcp4ConfigData {
            discover_try_count: discover.len() as u32,
            discover_timeout: discover.as_mut_ptr(),
            request_try_count: request.len() as u32,
            request_timeout: request.as_mut_ptr(),
            client_address: [0; 4],
            dhcp4_callback: 0,
            callback_context: null_mut(),
            option_count: options.len() as u32,
            option_list: options.as_mut_ptr(),
        };
        let started = clock.ms();
        ok(((*dhcp).configure)(dhcp, &config))?;
        let status = ((*dhcp).start)(dhcp, null_mut());
        let mut mode: Dhcp4ModeData = core::mem::zeroed();
        let mode_status = ((*dhcp).get_mode_data)(dhcp, &mut mode);
        ((*dhcp).stop)(dhcp);
        ((*dhcp).configure)(dhcp, null());
        ok(status)?;
        ok(mode_status)?;
        if mode.state != DHCP4_BOUND || mode.client_address == [0; 4] || mode.subnet_mask == [0; 4] {
            return Err(NOT_READY);
        }
        say!("dhcp: bound in {} ms", clock.ms() - started);
        Ok(http::Access { default: 0, address: mode.client_address, subnet: mode.subnet_mask, port: 0 })
    })();
    ((*binding).destroy_child)(binding, child);
    result
}

/// The station address the firmware's HTTP boot used for this image, when it was loaded over the network.
unsafe fn http_boot_address(boot: &BootServices, image: Handle) -> Option<http::Access> {
    let mut loaded = null_mut();
    (boot.handle_protocol)(image, &LOADED_IMAGE, &mut loaded);
    if loaded.is_null() {
        return None;
    }
    let mut path: *mut c_void = null_mut();
    (boot.handle_protocol)((*loaded.cast::<LoadedImage>()).device_handle, &DEVICE_PATH, &mut path);
    if path.is_null() {
        return None;
    }
    let bytes = core::slice::from_raw_parts(path.cast::<u8>(), path_length(path.cast())?);
    Nodes::new(bytes).find_map(|(kind, subtype, node)| {
        let address: [u8; 4] = node.get(4..8)?.try_into().ok()?;
        let subnet: [u8; 4] = node.get(23..27)?.try_into().ok()?;
        (kind == node::MESSAGING && subtype == node::IPV4 && address != [0; 4] && subnet != [0; 4])
            .then_some(http::Access { default: 0, address, subnet, port: 0 })
    })
}

/// A station address for `port`, the HTTP boot port's device path. In probe mode the address may come from this
/// image's own HTTP boot when DHCP is refused. An error says what the manager then has to say of the lab.
///
/// # Safety
/// `image` must be this application's handle.
pub unsafe fn station(
    boot: &BootServices,
    image: Handle,
    port: &[u8],
    clock: &Clock,
    probe: bool,
) -> Result<http::Access, &'static str> {
    let port = port_handle(boot, port, &DHCP4_SERVICE_BINDING).map_err(|status| {
        say!("the network port has no DHCP service ({:#x})", status);
        "the network port has no DHCP service"
    })?;
    match dhcp(boot, port, clock) {
        Ok(access) => Ok(access),
        Err(status) => {
            say!("dhcp: no address ({:#x})", status);
            let access = http_boot_address(boot, image).filter(|_| probe).ok_or("DHCP gave no address")?;
            say!("probe: asking with the address of this image's HTTP boot");
            Ok(access)
        }
    }
}

/// Asks the lab whether a test boot is pending. `url` is the query URL (`http://host[:port]/path`, not printed: it is
/// a site value).
///
/// # Safety
/// `boot` must be this firmware's boot services.
pub unsafe fn ask(boot: &BootServices, port: &[u8], url: &[u8], access: http::Access, clock: &Clock) -> Answer {
    let nic = match port_handle(boot, port, &HTTP_SERVICE_BINDING) {
        Ok(nic) => nic,
        Err(status) => {
            say!("the network port has no HTTP service ({:#x})", status);
            return Answer::None("the network port has no HTTP service");
        }
    };
    let started = clock.ms();
    let client = match http::Client::new(boot, nic, access, HTTP_TIMEOUT_MS) {
        Ok(client) => client,
        Err(status) => {
            say!("lab: HTTP configure failed ({:#x})", status);
            return Answer::None("HTTP could not be configured");
        }
    };
    if let Err(status) = get(&client, url) {
        say!("lab: the request failed ({:#x})", status);
        return Answer::None("the lab did not take the request");
    }
    let mut body = [0u8; 256];
    let (code, len) = match client.response(&mut body) {
        Ok(reply) => reply,
        Err(status) => {
            say!("lab: no response ({:#x})", status);
            return Answer::None("the lab did not respond");
        }
    };
    say!("lab: response in {} ms, status code {}, {} bytes", clock.ms() - started, code, len);
    if code != http::STATUS_200_OK {
        return Answer::None("the lab answered with an error status");
    }
    parse_answer(&body[..len])
}

unsafe fn get(client: &http::Client<'_>, url: &[u8]) -> Result<(), Status> {
    let wide = Wide::<512>::new(core::str::from_utf8(url).map_err(|_| INVALID_PARAMETER)?);
    let mut host = [0u8; 256];
    http::host_header(url, &mut host)?;
    let mut headers = [http::Header { name: b"Host\0".as_ptr(), value: host.as_ptr() }];
    client.request(http::GET, wide.as_ptr(), &mut headers)
}

/// The test boot on a port in a switch's group: the manager fetches the boot image and starts it, with a device path
/// that names the port, its address, and the boot URL, as the firmware's own HTTP boot gives an image. Returns only
/// when the image could not be started, or returned.
///
/// # Safety
/// `port` must be the HTTP boot port's whole device path; `image` this application's handle.
pub unsafe fn fetch(boot: &BootServices, image: Handle, port: &[u8], access: Option<http::Access>, clock: &Clock) -> Status {
    let result = (|| {
        let access = match access {
            Some(access) => access,
            None => station(boot, image, port, clock, false).map_err(|_| NOT_READY)?,
        };
        let url = &node_of(port, node::MESSAGING, node::URI).ok_or(NOT_FOUND)?[4..];
        let nic = port_handle(boot, port, &HTTP_SERVICE_BINDING)?;
        let started = clock.ms();
        let client = http::Client::new(boot, nic, access, HTTP_TIMEOUT_MS)?;
        get(&client, url)?;
        let (code, _, length) = client.first_response(&mut [])?;
        let length = length.filter(|length| (1..=BOOT_IMAGE_MAX).contains(length));
        let (http::STATUS_200_OK, Some(length)) = (code, length) else {
            say!("test loop: the lab gives no boot image (status code {})", code);
            return Err(LOAD_ERROR);
        };
        let mut pages = ImagePages::allocate(boot, length)?;
        let mut at = 0;
        while at < length {
            let end = length.min(at + PIECE);
            match client.more(&mut pages.page_bytes()[at..end])? {
                0 => return Err(LOAD_ERROR),
                got => at += got,
            }
        }
        drop(client);
        say!("test loop: {} bytes of boot image in {} ms", length, clock.ms() - started);

        // The started image finds its port, its address, and the lab by this path, and the path outlives this frame.
        let mut path = null_mut();
        ok((boot.allocate_pool)(LOADER_DATA, port.len(), &mut path))?;
        let bytes = core::slice::from_raw_parts_mut(path.cast::<u8>(), port.len());
        bytes.copy_from_slice(port);
        set_address(bytes, &access);
        let mut device = null_mut();
        let mut child = null_mut();
        ok((boot.install_protocol_interface)(&mut device, &DEVICE_PATH, 0, path))?;
        ok((boot.load_image)(0, image, path.cast(), pages.as_ref().as_ptr().cast(), length, &mut child))?;
        drop(pages);
        let mut loaded = null_mut();
        ok((boot.handle_protocol)(child, &LOADED_IMAGE, &mut loaded))?;
        (*loaded.cast::<LoadedImage>()).device_handle = device;
        say!("starting the image the manager fetched");
        ok((boot.start_image)(child, null_mut(), null_mut()))
    })();
    say!("the test loop's image did not start, or returned ({:#x})", result.err().unwrap_or(SUCCESS));
    result.err().unwrap_or(LOAD_ERROR)
}

/// Write the station's address and subnet into the IPv4 node of `path` (section 10.3.4).
fn set_address(path: &mut [u8], access: &http::Access) {
    let mut at = 0;
    while let Some(&[kind, subtype, low, high]) = path.get(at..at + 4) {
        let length = u16::from_le_bytes([low, high]) as usize;
        if kind == node::MESSAGING && subtype == node::IPV4 && length >= 27 {
            path[at + 4..at + 8].copy_from_slice(&access.address);
            path[at + 23..at + 27].copy_from_slice(&access.subnet);
        }
        if length < 4 {
            return;
        }
        at += length;
    }
}

/// The node of `path` of `kind` and `subtype`, with its header.
fn node_of(path: &[u8], kind: u8, subtype: u8) -> Option<&[u8]> {
    Nodes::new(path).find(|(k, s, _)| *k == kind && *s == subtype).map(|(_, _, bytes)| bytes)
}

/// The device path to load the boot image by: the recorded path when a load-file handle covers it to its end (the
/// firmware's HTTP boot child as a finished HTTP boot leaves it), else that port's HTTP boot child (its MAC node and
/// an IPv4 node) with the recorded URI node after its own path, written into `out`.
unsafe fn load_path(boot: &BootServices, port: &[u8], out: &mut [u8; 1024]) -> Option<usize> {
    let mut remaining = port.as_ptr();
    let mut handle = null_mut();
    if (boot.locate_device_path)(&LOAD_FILE, &mut remaining, &mut handle) == SUCCESS
        && *remaining == END_NODE[0]
        && port.len() <= out.len()
    {
        say!("test loop: a load-file handle covers the recorded HTTP boot path");
        out[..port.len()].copy_from_slice(port);
        return Some(port.len());
    }
    let mac = node_of(port, node::MESSAGING, node::MAC)?;
    let uri = node_of(port, node::MESSAGING, node::URI)?;
    let mut count = 0;
    let mut handles = null_mut();
    if (boot.locate_handle_buffer)(BY_PROTOCOL, &LOAD_FILE, null(), &mut count, &mut handles) != SUCCESS {
        return None;
    }
    let mut found = None;
    for index in 0..count {
        let mut path: *mut c_void = null_mut();
        if (boot.handle_protocol)(*handles.add(index), &DEVICE_PATH, &mut path) != SUCCESS || path.is_null() {
            continue;
        }
        let Some(length) = path_length(path.cast()) else { continue };
        let bytes = core::slice::from_raw_parts(path.cast::<u8>(), length);
        if node_of(bytes, node::MESSAGING, node::MAC) == Some(mac) && node_of(bytes, node::MESSAGING, node::IPV4).is_some() {
            // The child's own path, with its URI node (often an empty one before an HTTP boot has run) replaced by
            // the recorded one, or the recorded one after it.
            let mut at = 0;
            let mut fits = true;
            let mut replaced = None;
            for (kind, subtype, node_bytes) in Nodes::new(bytes) {
                let piece = if kind == node::MESSAGING && subtype == node::URI {
                    replaced = Some(node_bytes.len());
                    uri
                } else {
                    node_bytes
                };
                if at + piece.len() + uri.len() + END_NODE.len() > out.len() {
                    fits = false;
                    break;
                }
                out[at..at + piece.len()].copy_from_slice(piece);
                at += piece.len();
            }
            if fits {
                if replaced.is_none() {
                    out[at..at + uri.len()].copy_from_slice(uri);
                    at += uri.len();
                }
                out[at..at + END_NODE.len()].copy_from_slice(&END_NODE);
                let mut kinds = [0u8; 96];
                let kinds_len = options::kinds(bytes, &mut kinds);
                match replaced {
                    Some(len) => say!("test loop: the port's HTTP boot child is {}; its {}-byte URI node replaced by the recorded URI",
                                      core::str::from_utf8(&kinds[..kinds_len]).unwrap_or("?"), len),
                    None => say!("test loop: the port's HTTP boot child is {}; the recorded URI appended",
                                 core::str::from_utf8(&kinds[..kinds_len]).unwrap_or("?")),
                }
                found = Some(at + END_NODE.len());
                break;
            }
        }
    }
    (boot.free_pool)(handles.cast());
    found
}

unsafe fn boot_next(runtime: &RuntimeServices, http_option: Option<u16>) -> Status {
    let Some(number) = http_option else { return NOT_FOUND };
    let name = Wide::<16>::new("BootNext");
    let attributes = VARIABLE_NON_VOLATILE | VARIABLE_BOOTSERVICE_ACCESS | VARIABLE_RUNTIME_ACCESS;
    let bytes = number.to_le_bytes();
    let status = (runtime.set_variable)(name.as_ptr(), &GLOBAL_VARIABLE, attributes, 2, bytes.as_ptr().cast());
    if status != SUCCESS {
        say!("could not set BootNext ({:#x})", status);
        return status;
    }
    let mut text = [0u8; 8];
    say!("BootNext is {}; restarting into the firmware's HTTP boot", options::option_name(number, &mut text));
    (runtime.reset_system)(RESET_WARM, SUCCESS, 0, core::ptr::null())
}

/// Starts the firmware's HTTP boot. With `load-file`, `LoadImage` of the HTTP boot port's path (`load_path`); when
/// the firmware has no load-file handle for it, or refuses the load, `BootNext` and a reset instead, which the
/// firmware carries out as its own HTTP boot option. With `boot-next`, that alone. Returns only when no image could
/// be started (no option, or the reset refused), or the started image returned.
///
/// # Safety
/// `port` must be the HTTP boot port's whole device path; `image` this application's handle.
pub unsafe fn start_test_loop(
    boot: &BootServices,
    runtime: &RuntimeServices,
    image: Handle,
    port: &[u8],
    http_option: Option<u16>,
    path: TestPath,
) -> Status {
    if path == TestPath::LoadFile && is_whole_path(port) {
        let mut load = [0u8; 1024];
        match load_path(boot, port, &mut load) {
            Some(_) => {
                let mut child = null_mut();
                let status = (boot.load_image)(1, image, load.as_ptr(), null(), 0, &mut child);
                if status == SUCCESS {
                    say!("starting the image the firmware's HTTP boot fetched");
                    let status = (boot.start_image)(child, null_mut(), null_mut());
                    say!("the test loop's image returned ({:#x})", status);
                    return if status == SUCCESS { LOAD_ERROR } else { status };
                }
                say!("test loop: the firmware did not load the boot image ({:#x}); using BootNext", status);
            }
            None => say!("test loop: no load-file handle for the HTTP boot port; using BootNext"),
        }
    }
    boot_next(runtime, http_option)
}

/// Probe: whether the HTTP boot port's path resolves to a load-file handle, and which part of it that handle covers.
///
/// # Safety
/// `port` must be a device path.
pub unsafe fn report_load_file(boot: &BootServices, port: &[u8]) {
    if !is_whole_path(port) {
        say!("load-file: no HTTP boot path to resolve");
        return;
    }
    let mut remaining = port.as_ptr();
    let mut handle = null_mut();
    let status = (boot.locate_device_path)(&LOAD_FILE, &mut remaining, &mut handle);
    let covered = remaining as usize - port.as_ptr() as usize;
    let mut kinds = [0u8; 96];
    let covered_len = options::kinds(&port[..covered], &mut kinds);
    let mut rest = [0u8; 96];
    let rest_len = options::kinds(&port[covered..], &mut rest);
    say!(
        "load-file on the HTTP boot path: {:#x}, handle covers {}, remaining {}",
        status,
        core::str::from_utf8(&kinds[..covered_len]).unwrap_or("?"),
        core::str::from_utf8(&rest[..rest_len]).unwrap_or("?")
    );
}
