//! The catalog's parameterized draws: BreenGL's ([`crate::breengel`]), and a clip that only a translator needs.

pub use crate::breengel::draw::*;
use crate::{pipeline as p, stream::SourceInfo};

/// Intersect with the source footprint using wide geometry before any coordinate
/// division. A surviving copy_scaled fetch is in range even if its intermediate
/// two's-complement coordinate wraps a 32-bit word. An instance that [`inside`] took
/// stays as it is; a translator whose resource is smaller than the named one still cuts.
pub fn source_clip(pipe: u32, mut i: Instance, source: Option<SourceInfo>) -> Option<Instance> {
    let a = i.params.map(|v| v as i32 as i128);
    let bound = match pipe {
        p::COPY => {
            let t = source?;
            Some([-a[0], -a[1], t.width as i128 - a[0], t.height as i128 - a[1]])
        }
        p::COPY_SCALED => {
            let t = source?;
            let n = a[4];
            Some([
                a[0] - a[2] * n,
                a[1] - a[3] * n,
                a[0] + (t.width as i128 - a[2]) * n,
                a[1] + (t.height as i128 - a[3]) * n,
            ])
        }
        p::OVER | p::OVER_STRAIGHT | p::COVERAGE | p::COVERAGE_OVER => {
            let t = source?;
            Some([
                a[0] - a[2],
                a[1] - a[3],
                a[0] - a[2] + t.width as i128,
                a[1] - a[3] + t.height as i128,
            ])
        }
        _ => None,
    };
    if let Some(b) = bound {
        let r = i.rect.map(i128::from);
        let r = [
            r[0].max(b[0]),
            r[1].max(b[1]),
            r[2].min(b[2]),
            r[3].min(b[3]),
        ];
        if r[2] <= r[0] || r[3] <= r[1] {
            return None;
        }
        i.rect = r.map(|v| v.clamp(i32::MIN as i128, i32::MAX as i128) as i32);
    }
    Some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_keeps_to_its_source() {
        let tex = Some(SourceInfo { width: 5, height: 4, format: 0, invalid: false });
        let mut i = Instance { rect: [0, 0, 8, 8], params: [0; 16] };
        i.params[..3].copy_from_slice(&[(-2i32) as u32, (-1i32) as u32, 1]);
        assert_eq!(source_clip(p::COPY, i, tex).unwrap().rect, [2, 1, 7, 5]);
    }
}
