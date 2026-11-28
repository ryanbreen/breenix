//! A blocking action checks its committed result before the initiating serial.
use crate::input::Delivery;

pub(super) fn wait<S>(
    app: &mut S,
    window: u64,
    code: u16,
    mods: impl Iterator<Item = u16> + Clone,
    mut send: impl FnMut(&mut S, u16, bool) -> Result<u64, String>,
    mut observe: impl FnMut(&mut S) -> Result<(), String>,
    mut delivered: impl FnMut(u64) -> Result<Delivery, String>,
) -> Result<(), String> {
    if !(1..=255).contains(&code)
        || mods.clone().enumerate().any(|(i, modifier)| {
            modifier == code || mods.clone().take(i).any(|earlier| earlier == modifier)
        })
    {
        return Err("input chord has invalid or duplicate keys".into());
    }
    let mut held = Vec::new();
    let result = (|| {
        for key in mods.chain([code]) {
            held.push(key);
            let event = send(app, key, true)?;
            if key == code {
                observe(app)?;
            }
            let delivery = delivered(event)?;
            if delivery.window != window {
                return Err("action key reached another window".into());
            }
        }
        Ok(())
    })();
    let mut release = Ok(());
    for key in held.into_iter().rev() {
        let result = send(app, key, false)
            .and_then(&mut delivered)
            .and_then(|delivery| {
                if delivery.window == window {
                    Ok(())
                } else {
                    Err("action release reached another window".into())
                }
            });
        if release.is_ok() {
            release = result;
        }
    }
    result.and(release)
}
