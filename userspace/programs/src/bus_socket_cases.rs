//! Cross-check the directory and descriptor views against each other and
//! socket table rows against real descriptors, including unnamed endpoints.
use super::{setuid, in_child};
use breenix_suite::suite::{check, value, CaseResult};
use libbreenix::types::Fd;
use std::{
    fs,
    io::Read,
    net::{TcpListener, UdpSocket},
    os::{fd::AsRawFd, unix::net::UnixStream},
};

fn io_error(e: std::io::Error) -> String {
    e.to_string()
}

fn names(path: &str) -> Result<Vec<String>, String> {
    fs::read_dir(path)
        .map_err(|e| format!("{path}: {e}"))?
        .map(|entry| {
            entry
                .map_err(io_error)?
                .file_name()
                .into_string()
                .map_err(|_| "non-ASCII bus name".into())
        })
        .collect()
}

pub fn buses() -> CaseResult {
    let drivers = fs::read_to_string("/proc/breenix/pci-drivers").map_err(io_error)?;
    let mut pci = Vec::new();
    for bus in names("/proc/bus/pci")? {
        let dir = format!("/proc/bus/pci/{bus}");
        for function in names(&dir)? {
            let path = format!("{dir}/{function}");
            let bdf = format!("{bus}:{function}");
            let raw = fs::read(&path).map_err(io_error)?;
            // PCI Local Bus §6.1, byte 0 begins the vendor ID.
            check(raw.len() == 256 && raw[..2] != [255; 2], &path)?;
            check(
                drivers.lines().any(|s| {
                    s.split_once(' ')
                        .is_some_and(|(id, name)| id == bdf && !name.is_empty())
                }),
                &bdf,
            )?;
            pci.push((path, raw));
        }
    }
    check(pci.len() == drivers.lines().count(), "PCI function count")?;
    check(
        !fs::exists("/proc/bus/pci/devices").map_err(io_error)?,
        "undocumented PCI summary",
    )?;
    // The devices, among their interfaces, which have no devnum.
    let mut devices = Vec::new();
    for name in names("/sys/bus/usb/devices")? {
        let dir = format!("/sys/bus/usb/devices/{name}");
        if let Ok(devnum) = fs::read_to_string(format!("{dir}/devnum")) {
            let devnum = devnum.trim().parse::<u32>().map_err(|e| e.to_string())?;
            devices.push((devnum, fs::read(format!("{dir}/descriptors")).map_err(io_error)?));
        }
    }
    let text = fs::read_to_string("/proc/bus/usb/devices").map_err(io_error)?;
    let mut usb = 0;
    for bus in names("/dev/bus/usb")? {
        let dir = format!("/dev/bus/usb/{bus}");
        for number in names(&dir)? {
            let path = format!("{dir}/{number}");
            let raw = fs::read(&path).map_err(io_error)?;
            // USB 2.0 tables 9-8 and 9-10: device followed by bNumConfigurations records.
            check(
                raw.len() >= 18 && raw[..2] == [18, 1] && raw[17] != 0,
                &path,
            )?;
            let mut off = 18;
            for _ in 0..raw[17] {
                check(
                    raw.len() >= off + 9 && raw[off..off + 2] == [9, 2],
                    "configuration header",
                )?;
                let total = u16::from_le_bytes([raw[off + 2], raw[off + 3]]) as usize;
                check(total >= 9, "short configuration")?;
                off += total;
            }
            let id = format!(
                "Vendor={:02x}{:02x} ProdID={:02x}{:02x}",
                raw[9], raw[8], raw[11], raw[10]
            );
            let address = number.parse::<u8>().map_err(|e| e.to_string())?;
            let found = text.split("T:").any(|s| {
                s.contains(&format!("Dev#={address:3} ")) && s.contains(&id) && s.contains("C:")
            });
            check(off == raw.len() && found, &format!("{path} {id}"))?;
            let own = devices.iter().find(|(devnum, _)| *devnum == u32::from(address));
            check(own.is_some_and(|(_, descriptors)| *descriptors == raw), &format!("{path} in sysfs"))?;
            usb += 1;
        }
    }
    check(
        usb == text.matches("T:  Bus=").count() && usb == devices.len(),
        "USB topology count",
    )?;
    value("pci", pci.len() as i64, "", None);
    value("usb", usb as i64, "", None);
    #[cfg(target_arch = "x86_64")]
    check(
        !pci.is_empty()
            && usb > 0
            && drivers.contains(" xhci\n")
            && text.contains("I:")
            && text.contains("E:"),
        "missing hardware inventory",
    )?;
    if let Some((path, raw)) = pci.first() {
        let mut inherited = fs::File::open(path).map_err(io_error)?;
        in_child(|| {
            if setuid(4242) != 0 {
                return Err("setuid failed".into());
            }
            let mut bytes = Vec::new();
            inherited.read_to_end(&mut bytes).map_err(io_error)?;
            if bytes != raw[..64] || fs::read(path).map_err(io_error)? != raw[..64] {
                return Err("non-root PCI boundary".into());
            }
            Ok(())
        })?;
    }
    Ok(())
}

pub fn sockets() -> CaseResult {
    let tcp = TcpListener::bind("127.0.0.1:0").map_err(io_error)?;
    let udp = UdpSocket::bind("127.0.0.1:0").map_err(io_error)?;
    let (a, b) = UnixStream::pair().map_err(io_error)?;
    for (table, fd, port, state) in [
        (
            "tcp",
            tcp.as_raw_fd(),
            tcp.local_addr().map_err(io_error)?.port(),
            "0A",
        ),
        (
            "udp",
            udp.as_raw_fd(),
            udp.local_addr().map_err(io_error)?.port(),
            "07",
        ),
        ("unix", a.as_raw_fd(), 0, "03"),
        ("unix", b.as_raw_fd(), 0, "03"),
    ] {
        let ino = libbreenix::fs::fstat(Fd::from_raw(fd as u64))?
            .st_ino
            .to_string();
        let path = format!("/proc/net/{table}");
        let data = fs::read_to_string(&path).map_err(io_error)?;
        let found = data.lines().skip(1).any(|s| {
            let cols: Vec<_> = s.split_whitespace().collect();
            if table == "unix" {
                cols.len() >= 7 && cols[4] == "0001" && cols[5] == state && cols[6] == ino
            } else {
                cols.len() >= 10
                    && cols[1] == format!("0100007F:{port:04X}")
                    && cols[3] == state
                    && cols[4] == "00000000:00000000"
                    && cols[5] == "00:00000000"
                    && cols[6] == "00000000"
                    && cols[7] == "0"
                    && cols[8] == "0"
                    && cols[9] == ino
            }
        });
        check(found, &format!("{path} missing socket {ino} port {port}"))?;
    }
    Ok(())
}
