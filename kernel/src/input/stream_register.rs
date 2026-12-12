/// The shared registration interface. USB HID and ARM virtio-input supply the
/// same driver-neutral description from their task-context initialization paths.
pub fn register_hardware(
    description: super::hardware::Description,
) -> Result<super::hardware::Device, &'static str> {
    register_hardware_devices([description]).map(|[device]| device)
}

/// Validate and reserve the whole set before publishing either host input device.
pub(super) fn register_hardware_devices<const N: usize>(
    descriptions: [super::hardware::Description; N],
) -> Result<[super::hardware::Device; N], &'static str> {
    crate::arch_without_interrupts(|| {
        let mut s = STATE.lock();
        if s.next_hardware as usize + N > super::hardware::DEVICE_LIMIT {
            return Err("hardware input identities exhausted");
        }
        s.devices.0.try_reserve(N).map_err(|_| "hardware input device allocation")?;
        Ok(descriptions.map(|description| {
            let id = s.next_hardware;
            s.next_hardware += 1;
            s.devices.insert_reserved(id, Device {
                capabilities: description.capabilities,
                injector_time: false,
                last_time: 0,
                modifiers: 0,
                reserved: 0,
                held: Vec::new(),
            });
            super::hardware::Device { id, keyboard: description.keyboard }
        }))
    })
}
