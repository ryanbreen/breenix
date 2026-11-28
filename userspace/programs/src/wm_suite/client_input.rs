use libbreenix::{input::abi::advance_watermark, window::abi::WindowEvent};

pub(super) fn record(events: &mut Vec<WindowEvent>, processed: &mut u64, event: WindowEvent) {
    events.push(event);
    *processed = advance_watermark(*processed, event.serial);
}
