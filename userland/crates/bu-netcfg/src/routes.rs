use super::*;
/// Read local names without converting non-UTF-8 aliases to replacement characters.
pub fn local_name(data: &[u8], ip: Ip) -> Option<&[u8]> {
    lines(data).find_map(|l| {
        let mut f = bu_inet::fields(l);
        (ipv4(f.next()?).ok()? == ip).then(|| f.next()).flatten()
    })
}

pub fn routes(n: &Net, numeric: bool, extended: bool, w: &mut dyn Write) -> Result<()> {
    let names = if numeric {
        vec![]
    } else {
        optional(n.root.join("etc/hosts"))?
    };
    writeln!(w, "Kernel IP routing table")?;
    writeln!(
        w,
        "Destination     Gateway         Genmask         Flags {}",
        if extended {
            "  MSS Window  irtt Iface"
        } else {
            "Metric Ref    Use Iface"
        }
    )?;
    for row in lines(&n.table("route")?).skip(1) {
        let r = Route::parse(row)?;
        let dst = if !numeric && r.dest.prefix_len() == 0 {
            "default".into()
        } else {
            r.dest.address().to_string()
        };
        padded(w, dst.as_bytes(), 16)?;
        if r.gateway.is_unspecified() {
            padded(w, r.gateway.to_string().as_bytes(), 16)?
        } else {
            padded(
                w,
                local_name(&names, r.gateway).unwrap_or(r.gateway.to_string().as_bytes()),
                16,
            )?
        }
        let flags: String = [
            (1, 'U'),
            (2, 'G'),
            (4, 'H'),
            (8, 'R'),
            (16, 'D'),
            (32, 'M'),
            (512, '!'),
        ]
        .into_iter()
        .filter_map(|(m, c)| (r.flags & m != 0).then_some(c))
        .collect();
        write!(w, "{:<16}{:<6}", r.dest.netmask(), flags)?;
        if extended {
            write!(w, "{:5} {:<6} {:5} ", r.mtu, r.window, r.irtt)?
        } else {
            write!(w, "{:<6} {:<6} {:3} ", r.metric, r.refs, r.uses)?
        }
        w.write_all(r.dev)?;
        w.write_all(b"\n")?;
    }
    Ok(())
}
pub fn route_change(n: &mut Net, add: bool, ip_style: bool, args: Args) -> Result<()> {
    let network = !ip_style && args.first().copied() == Some(b"-net");
    let args = if !ip_style && matches!(args.first().copied(), Some(b"-net" | b"-host")) {
        &args[1..]
    } else {
        args
    };
    let args = if ip_style && args.first().copied() == Some(b"to") {
        &args[1..]
    } else {
        args
    };
    let (target, mut args) = args.split_first().ok_or_else(invalid)?;
    let mut dst = if ip_style && target.contains(&b'/') {
        let mut parts = target.splitn(2, |&b| b == b'/');
        let mut bytes = [0u8; 4];
        for (i, octet) in parts
            .next()
            .ok_or_else(invalid)?
            .split(|&b| b == b'.')
            .enumerate()
        {
            *bytes.get_mut(i).ok_or_else(invalid)? = num(octet)?;
        }
        Cidr::new(
            Ip::from(bytes).into(),
            num(parts.next().ok_or_else(invalid)?)?,
        )
        .ok_or_else(invalid)?
    } else {
        prefix(target)?
    };
    let mut args_contain_mask = false;
    let (mut gw, mut dev, mut metric) = (None, None, None);
    while let Some((&key, rest)) = args.split_first() {
        if !ip_style && rest.is_empty() && dev.is_none() {
            dev = Some(name(key)?);
            break;
        }
        let (&arg, tail) = rest.split_first().ok_or_else(invalid)?;
        match key {
            b"via" if ip_style && gw.is_none() => gw = Some(ipv4(arg)?),
            b"gw" if !ip_style && gw.is_none() => gw = Some(ipv4(arg)?),
            b"dev" if dev.is_none() => dev = Some(name(arg)?),
            b"metric" if metric.is_none() => metric = Some(num(arg)?),
            b"netmask" if !ip_style => {
                args_contain_mask = true;
                dst = Cidr::from_netmask(ipv4(target)?, ipv4(arg)?).ok_or_else(invalid)?
            }
            _ => return Err(invalid()),
        }
        args = tail
    }
    if network && dst.prefix_len() == 32 && !target.contains(&b'/') && !args_contain_mask {
        if !dst.address().is_unspecified() {
            return Err(invalid());
        }
        dst = prefix(b"default")?;
    }
    n.route(add, dst, gw, dev, metric)
}
