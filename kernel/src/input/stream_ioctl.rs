impl InputFile {
    pub fn ioctl(&self, request: u64, arg: u64) -> Result<u64, u64> {
        retire_descriptors();
        let reader = self.reader.ok_or(ENOTTY as u64)?;
        // A reader taken back with the seat takes no more controls.
        if STATE.lock().readers.get(&reader).is_some_and(|r| r.revoked) {
            return Err(EIO as u64);
        }
        if request == ioctl::OUTCOME {
            let query = userptr::copy_from_user::<Disposition>(arg as *const _)?;
            let result = outcome(query.serial).unwrap_or(Disposition {
                serial: query.serial,
                ..Disposition::default()
            });
            userptr::copy_to_user(arg as *mut Disposition, &result)?;
            return Ok(0);
        }
        if request == ioctl::CAPABILITIES {
            let mut query = userptr::copy_from_user::<input_abi::Capabilities>(arg as *const _)?;
            if query.count as usize > MAX_CAPABILITIES {
                return Err(EINVAL as u64);
            }
            // Copy user memory after releasing the stream lock. The snapshot
            // remains valid if the device detaches during the copy.
            let entries = {
                let state = STATE.lock();
                let caps = &state.devices.get(&query.device).ok_or(ENODEV as u64)?.capabilities;
                let mut entries = Vec::new();
                entries.try_reserve_exact(caps.len()).map_err(|_| ENOMEM as u64)?;
                entries.extend_from_slice(caps);
                entries
            };
            let capacity = query.count as usize;
            query.count = entries.len() as u32;
            if capacity >= entries.len() {
                for (index, entry) in entries.iter().enumerate() {
                    let address = query.entries.checked_add((index * core::mem::size_of::<Capability>()) as u64)
                        .ok_or(EFAULT as u64)?;
                    userptr::copy_to_user(address as *mut Capability, entry)?;
                }
            }
            userptr::copy_to_user(arg as *mut input_abi::Capabilities, &query)?;
            return Ok(0);
        }
        let caller = crate::window::Caller::current().map_err(|e| e as u64)?;
        let selection = if request == ioctl::GRAB {
            let selection: input_abi::Selection = userptr::copy_from_user(arg as *const _)?;
            if selection.reserved != 0 || selection.count as usize > MAX_CAPABILITIES {
                return Err(EINVAL as u64);
            }
            let mut ids = Vec::new();
            ids.try_reserve_exact(selection.count as usize).map_err(|_| ENOMEM as u64)?;
            for n in 0..selection.count as u64 {
                let addr = selection.devices.checked_add(n * 4).ok_or(EFAULT as u64)?;
                let id = userptr::copy_from_user(addr as *const u32)?;
                if ids.contains(&id) {
                    return Err(EINVAL as u64);
                }
                ids.push(id);
            }
            Some(ids)
        } else {
            None
        };
        let outcome = if request == ioctl::DISPOSITION {
            Some(userptr::copy_from_user::<Disposition>(arg as *const _)?)
        } else {
            None
        };
        let _read = self.read_gate.lock();
        // Keep claim authority stable until the input transaction commits.
        let reg = crate::window::REGISTRY.lock();
        if !reg.is_compositor(&caller) {
            return Err(EPERM as u64);
        }
        let epoch = reg.claim.as_ref().unwrap().epoch;
        match request {
            ioctl::GRAB => {
                let ids = selection.unwrap();
                let mut s = STATE.lock();
                if s.grab.as_ref().is_some_and(|g| g.reader != reader) {
                    return Err(EBUSY as u64);
                }
                if ids.iter().any(|id| s.devices.get(id).is_none()) {
                    return Err(ENODEV as u64);
                }
                let State { readers, ledger, .. } = &mut *s;
                let r = readers.get_mut(&reader).unwrap();
                for batch in r.batches.drain(..) {
                    for record in &batch.records {
                        let serial = record.serial;
                        if let Some(row) = row_mut(ledger, serial).filter(|row| row.outcome.is_none()) {
                            row.outcome = Some(Disposition {
                                serial,
                                disposition: disposition::REJECTED,
                                reason: reason::GRAB,
                                ..Disposition::default()
                            });
                        }
                    }
                }
                r.events = 0;
                r.dropped = None;
                let regrab = s.grab.is_some();
                if regrab {
                    s.release_grab(reader, disposition::REJECTED, reason::GRAB);
                }
                for (id, d) in &mut s.devices.0 {
                    if ids.is_empty() || ids.contains(id) {
                        d.held.clear();
                        d.modifiers = 0;
                        d.reserved = 0;
                    }
                }
                s.grab = Some(Grab {
                    reader,
                    devices: ids,
                    holder: caller.tgid,
                    epoch,
                });
                // Publish the service wake after releasing STATE; the wait
                // predicate observes the wake generation without taking STATE.
                drop(s);
                drop(reg);
                if regrab {
                    wake_service();
                }
                Ok(0)
            }
            ioctl::UNGRAB => {
                let mut s = STATE.lock();
                if s.grab.as_ref().is_none_or(|g| g.reader != reader) {
                    return Err(EPERM as u64);
                }
                s.release_grab(reader, disposition::REJECTED, reason::GRAB);
                drop(s);
                drop(reg);
                wake_readers();
                wake_service();
                Ok(0)
            }
            ioctl::DISPOSITION => {
                let d = outcome.unwrap();
                if d.reserved != 0
                    || d.serial == 0
                    || !(1..=5).contains(&d.disposition)
                    || d.reason > reason::COMPOSITOR_DIED
                    || ((d.disposition == disposition::DELIVERED
                        || d.disposition == disposition::CLIENT_REJECTED)
                        && d.window == 0)
                {
                    return Err(EINVAL as u64);
                }
                if d.window != 0 && !reg.windows.contains_key(&d.window) {
                    return Err(ENOENT as u64);
                }
                let mut s = STATE.lock();
                if !s.grab.as_ref().is_some_and(|g| {
                    g.reader == reader && g.holder == caller.tgid && g.epoch == epoch
                }) {
                    return Err(EPERM as u64);
                }
                let row = row_mut(&mut s.ledger, d.serial).ok_or(ENOENT as u64)?;
                if row.reader != Some(reader) {
                    return Err(EPERM as u64);
                }
                if d.derived != 0 {
                    // A derived outcome cannot cover a missing source outcome.
                    if s.derivations.get(&(d.serial, d.derived)).is_some() {
                        return Err(EALREADY as u64);
                    }
                    s.derivations.0.try_reserve(1).map_err(|_| ENOMEM as u64)?;
                    s.save_derivation((d.serial, d.derived), d);
                    return Ok(0);
                }
                if row.outcome.is_some() {
                    return Err(EALREADY as u64);
                }
                let event = row.event;
                if event.kind == kind::KEY && d.disposition == disposition::DELIVERED {
                    if event.value == 1 {
                        // Reserve the recipient and its eventual release before
                        // accepting a press that can outlive the descriptor.
                        let recipients = s.recipients.len() + 1;
                        s.recipient_admission(recipients)?;
                        let key = (event.device, event.serial);
                        let at = s.recipients.binary_search_by_key(&key, |entry| entry.0).unwrap_err();
                        s.recipients.insert(at, (key, Held { event, window: d.window }));
                    } else if event.value == 0 {
                        s.recipients.retain(|((device, serial), held)| {
                            !(*device == event.device
                                && *serial < event.serial
                                && held.event.code == event.code
                                && held.window == d.window)
                        });
                    }
                }
                row_mut(&mut s.ledger, d.serial).unwrap().outcome = Some(d);
                // Publish the service wake after releasing STATE; the wait
                // predicate observes the wake generation without taking STATE.
                drop(s);
                drop(reg);
                wake_service();
                Ok(0)
            }
            _ => Err(ENOTTY as u64),
        }
    }
}

crate::syscall::plain_data::plain_data! {
    input_abi::Capabilities { device, count, entries }
    Disposition { serial, window, disposition, reason, derived, reserved }
    input_abi::Selection { devices, count, reserved }
}
