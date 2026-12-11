//! Actual compressed display rows retained until the suite uploads them off-box.
use alloc::{string::String,vec::Vec};
static ROWS:spin::Mutex<Vec<u8>>=spin::Mutex::new(Vec::new());
pub(super) fn line(text:String)->Result<(),&'static str> {
    line_text(&text)
}
pub(super) fn line_text(text:&str)->Result<(),&'static str> {
    let mut rows=ROWS.lock();
    if rows.len().saturating_add(text.len()+1)>2<<20 {return Err("display artifact exceeds bound");}
    rows.try_reserve(text.len()+1).map_err(|_|"display artifact storage exhausted")?;
    rows.extend_from_slice(text.as_bytes());rows.push(b'\n');Ok(())
}
pub(super) fn take(trailer: Option<&str>) -> Result<Vec<u8>, i32> {
    if let Some((row, anchor)) = super::clock::export() {
        if line(row).is_ok() { crate::serial_println!("{}", anchor); }
        else { crate::serial_println!("GT710_CLOCK_ERROR upload storage exhausted"); }
    }
    match super::display_evidence::export() {
        Ok(records) => for (row, anchor) in records {
            if line(row).is_ok() { crate::serial_println!("{}", anchor); }
            else { crate::serial_println!("GT710_DISPLAY_EVIDENCE_ERROR upload storage exhausted"); }
        },
        Err(reason) => crate::serial_println!("GT710_DISPLAY_EVIDENCE_ERROR {}", reason),
    }
    match super::display_evidence::export_transitions() {
        Ok(records) => for (row, anchor) in records {
            if line(row).is_ok() { crate::serial_println!("{}", anchor); }
            else { crate::serial_println!("GT710_DISPLAY_EVIDENCE_ERROR upload storage exhausted"); }
        },
        Err(reason) => crate::serial_println!("GT710_DISPLAY_EVIDENCE_ERROR {}", reason),
    }
    if let Some((text, anchor)) = super::timing::export() {
        // A transport overflow leaves a missing record, which the decoder rejects.
        let _ = line(text);
        crate::serial_println!("{}", anchor);
    }
    let mut rows = ROWS.lock();
    if let Some(trailer) = trailer.filter(|_| !rows.is_empty()) {
        rows.try_reserve(trailer.len()).map_err(|_| -12)?;
        rows.extend_from_slice(trailer.as_bytes());
    }
    Ok(core::mem::take(&mut *rows))
}

/// Op 6 (RELEASE_CACHES): keep room for the retained rows and no more. `line_text` reserves
/// a line's room in the call that writes it, so op 6 takes back only unused room. False
/// when the smaller allocation fails; the rows then keep their storage.
#[cfg(target_os="none")]
pub(super) fn release_spare() -> bool {
    let mut rows = ROWS.lock();
    if rows.capacity() == rows.len() { return true; }
    let mut exact = Vec::new();
    if exact.try_reserve_exact(rows.len()).is_err() { return false; }
    exact.extend_from_slice(&rows);
    let old = core::mem::replace(&mut *rows, exact);
    drop(rows);
    drop(old);
    true
}

pub(super) fn used() -> usize { ROWS.lock().len() }

#[cfg(target_os="none")]
pub(super) fn capacity() -> usize { ROWS.lock().capacity() }
