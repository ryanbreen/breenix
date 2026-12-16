//! USB 2.0 chapter 9, tables 9-5, 9-8, 9-10, 9-12 and 9-13.
//! Descriptor type codes, fixed prefix lengths, field offsets and bits
//! below refer to those wire layouts. Multi-byte fields are little endian.
use std::io::{self, Write};

fn word(d: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([d[i], d[i + 1]])
}

pub(super) fn device(raw: &[u8]) -> Option<(&[u8], &[u8])> {
    raw.split_at_checked(18).filter(|(d, _)| d[..2] == [18, 1])
}

// Advance by wTotalLength before checking the children. A bad child
// invalidates this configuration but leaves the next boundary known.
fn configuration<'a>(rest: &mut &'a [u8]) -> Option<Vec<&'a [u8]>> {
    let bytes = std::mem::take(rest);
    let config = bytes.get(..9)?;
    if config[..2] != [9, 2] {
        return None;
    }
    let total = usize::from(word(config, 2));
    let mut descriptors = bytes.get(9..total)?;
    *rest = &bytes[total..];
    let mut parts = vec![config];
    while !descriptors.is_empty() {
        let len = usize::from(descriptors[0]);
        let min = match descriptors.get(1)? {
            1 | 2 => return None,
            4 => 9,
            5 => 7,
            _ => 2,
        };
        if len < min {
            return None;
        }
        parts.push(descriptors.get(..len)?);
        descriptors = &descriptors[len..];
    }
    Some(parts)
}

pub(super) fn dump(
    out: &mut dyn Write,
    device: &[u8],
    mut configs: &[u8],
    strings: [&[u8]; 3],
    superspeed: bool,
) -> io::Result<()> {
    dump_parts(out, &[device], strings, superspeed)?;
    for index in 0..device[17] {
        if let Some(parts) = configuration(&mut configs) {
            dump_parts(out, &parts, strings, superspeed)?;
        } else {
            let _ = writeln!(
                io::stderr().lock(),
                "Couldn't get configuration descriptor {index}, some information will be missing"
            );
            if configs.is_empty() {
                break;
            }
        }
    }
    Ok(())
}

fn dump_parts(
    out: &mut dyn Write,
    parts: &[&[u8]],
    strings: [&[u8]; 3],
    superspeed: bool,
) -> io::Result<()> {
    let mut hid = false;
    for &d in parts {
        let (indent, name) = match d[1] {
            1 => ("", "Device"),
            2 => ("  ", "Configuration"),
            4 => ("    ", "Interface"),
            5 => ("      ", "Endpoint"),
            // HID 1.11 §6.2.1. Other class/vendor records remain visible as raw bytes.
            0x21 if hid && d.len() >= 6 && d.len() >= 6 + 3 * usize::from(d[5]) => {
                writeln!(out, "        HID Device Descriptor:")?;
                writeln!(out, "          bLength             {:5}", d[0])?;
                writeln!(out, "          bDescriptorType     {:5}", d[1])?;
                writeln!(
                    out,
                    "          bcdHID              {:2x}.{:02x}",
                    d[3], d[2]
                )?;
                let country = if d[4] == 0 { " Not supported" } else { "" };
                writeln!(out, "          bCountryCode        {:5}{country}", d[4])?;
                writeln!(out, "          bNumDescriptors     {:5}", d[5])?;
                for item in d[6..].chunks_exact(3).take(usize::from(d[5])) {
                    writeln!(out, "          bDescriptorType     {:5} (null)", item[0])?;
                    writeln!(out, "          wDescriptorLength   {:5}", word(item, 1))?;
                }
                continue;
            }
            _ => {
                write!(out, "      ** UNRECOGNIZED: ")?;
                for byte in d {
                    write!(out, " {byte:02x}")?
                }
                writeln!(out)?;
                continue;
            }
        };
        writeln!(out, "{indent}{name} Descriptor:")?;
        writeln!(out, "{indent}  bLength             {:5}", d[0])?;
        writeln!(out, "{indent}  bDescriptorType     {:5}", d[1])?;
        match d[1] {
            1 => {
                writeln!(out, "  bcdUSB              {:2x}.{:02x}", d[3], d[2])?;
                writeln!(out, "  bDeviceClass        {:5} [unknown]", d[4])?;
                writeln!(out, "  bDeviceSubClass     {:5} [unknown]", d[5])?;
                writeln!(out, "  bDeviceProtocol     {:5} ", d[6])?;
                writeln!(out, "  bMaxPacketSize0     {:5}", d[7])?;
                for (i, label) in ["idVendor", "idProduct"].iter().enumerate() {
                    write!(out, "  {label:19}0x{:04x} ", word(d, 8 + 2 * i))?;
                    out.write_all(strings[i])?;
                    writeln!(out)?;
                }
                writeln!(out, "  bcdDevice           {:2x}.{:02x}", d[13], d[12])?;
                for (i, label) in ["iManufacturer", "iProduct", "iSerial"].iter().enumerate() {
                    write!(out, "  {label:20}{:5} ", d[14 + i])?;
                    if d[14 + i] != 0 {
                        out.write_all(strings[i])?
                    }
                    writeln!(out)?;
                }
                writeln!(out, "  bNumConfigurations  {:5}", d[17])?;
            }
            2 => {
                hid = false;
                writeln!(out, "    wTotalLength       0x{:04x}", word(d, 2))?;
                writeln!(out, "    bNumInterfaces      {:5}", d[4])?;
                writeln!(out, "    bConfigurationValue {:5}", d[5])?;
                writeln!(out, "    iConfiguration      {:5} ", d[6])?;
                writeln!(out, "    bmAttributes         0x{:02x}", d[7])?;
                writeln!(
                    out,
                    "      {}",
                    if d[7] & 64 == 0 {
                        "(Bus Powered)"
                    } else {
                        "Self Powered"
                    }
                )?;
                if d[7] & 32 != 0 {
                    writeln!(out, "      Remote Wakeup")?
                }
                // USB 3.2 table 9-21 vs USB 2.0 table 9-10.
                let unit = if superspeed { 8 } else { 2 };
                writeln!(
                    out,
                    "    MaxPower            {:5}mA",
                    u16::from(d[8]) * unit
                )?;
            }
            4 => {
                // HID 1.11 §4.1, class code 3. Descriptor type 0x21
                // has other meanings outside a HID interface.
                hid = d[5] == 3;
                for (label, v) in ["bInterfaceNumber", "bAlternateSetting", "bNumEndpoints"]
                    .iter()
                    .zip(&d[2..])
                {
                    writeln!(out, "      {label:20}{v:5}")?;
                }
                writeln!(out, "      bInterfaceClass     {:5} [unknown]", d[5])?;
                writeln!(out, "      bInterfaceSubClass  {:5} [unknown]", d[6])?;
                writeln!(out, "      bInterfaceProtocol  {:5} ", d[7])?;
                writeln!(out, "      iInterface          {:5} ", d[8])?;
            }
            5 => endpoint(out, d)?,
            _ => unreachable!(),
        }
    }
    Ok(())
}

fn endpoint(out: &mut dyn Write, d: &[u8]) -> io::Result<()> {
    let direction = if d[2] & 128 != 0 { "IN" } else { "OUT" };
    let flags = usize::from(d[3]);
    let transfer = ["Control", "Isochronous", "Bulk", "Interrupt"][flags & 3];
    let sync = ["None", "Asynchronous", "Adaptive", "Synchronous"][(flags >> 2) & 3];
    let usage = ["Data", "Feedback", "Implicit feedback Data", "Reserved"][(flags >> 4) & 3];
    let packet = word(d, 4);
    writeln!(
        out,
        "        bEndpointAddress     0x{:02x}  EP {} {direction}",
        d[2],
        d[2] & 15
    )?;
    writeln!(out, "        bmAttributes        {:5}", d[3])?;
    writeln!(out, "          Transfer Type            {transfer}")?;
    writeln!(out, "          Synch Type               {sync}")?;
    writeln!(out, "          Usage Type               {usage}")?;
    writeln!(
        out,
        "        wMaxPacketSize     0x{packet:04x}  {}x {} bytes",
        1 + ((packet >> 11) & 3),
        packet & 0x7ff
    )?;
    writeln!(out, "        bInterval           {:5}", d[6])
}
