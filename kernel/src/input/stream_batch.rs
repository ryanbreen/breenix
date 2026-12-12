fn reserve_batch(events: usize, len: usize) -> Result<Arc<Batch>, u64> {
    let mut records = Vec::new();
    let mut bytes = Vec::new();
    records.try_reserve_exact(events).map_err(|_| ENOMEM as u64)?;
    bytes.try_reserve_exact(len).map_err(|_| ENOMEM as u64)?;
    Arc::try_new(Batch { records, bytes }).map_err(|_| ENOMEM as u64)
}

impl Batch {
    fn push(&mut self, record: &Record) {
        self.records.push(record.event);
        encode(&record.event, &mut self.bytes);
        self.bytes.extend_from_slice(&record.payload);
    }
}

fn encode(e: &Event, bytes: &mut Vec<u8>) {
    bytes.extend_from_slice(&e.serial.to_le_bytes());
    bytes.extend_from_slice(&e.time_ns.to_le_bytes());
    bytes.extend_from_slice(&e.device.to_le_bytes());
    bytes.extend_from_slice(&e.kind.to_le_bytes());
    bytes.extend_from_slice(&e.code.to_le_bytes());
    bytes.extend_from_slice(&e.value.to_le_bytes());
    bytes.extend_from_slice(&e.flags.to_le_bytes());
}
