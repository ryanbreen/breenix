//! G7 device checks from gpu.md section 1.7 and gpu-abi.md's display interface.
use super::common::*;
use super::isolation::spawn;
use libbreenix::gpu::abi::{self, Plain};
use breenix_suite::suite::{value, CaseError, CaseResult};
use libbreenix::{gpu, graphics};
type R<T> = Result<T, CaseError>;
const A: u32 = 0xffd15321;
const B: u32 = 0xff25b3e7;
const EBUSY: i64 = 16;
fn modes() -> R<[u8; 256]> {
    let mut a = [0u8; 256];
    let r = unsafe { gpu::call(abi::op::MODES, a.as_mut_ptr(), a.len()) };
    ensure(r == 0, || format!("MODES: {}", errno(r)))?;
    Ok(a)
}
fn mode(index: u32) -> R<()> {
    let mut a = [index, 0, 0, 0];
    let r = unsafe { gpu::call(abi::op::SET_MODE, a.as_mut_ptr().cast(), 16) };
    ensure(r == 0, || format!("SET_MODE {index}: {}", errno(r)))
}
fn take() -> R<()> {
    graphics::take_over_display().map_err(|e| fail_msg(format!("take: {e:?}")))
}
fn back() -> R<()> {
    graphics::give_back_display().map_err(|e| fail_msg(format!("give back: {e:?}")))
}
fn present(ctx: u64, t: u64) -> R<u64> {
    let p = present_view(ctx, t)?.ok_or_else(|| fail_msg("present case exceeds display".to_string()))?;
    Ok(p.fence)
}

fn setup(w: u32, h: u32, colour: u32) -> R<(u64, u64, Canvas)> {
    take()?;
    let c = context()?;
    let t = scanout_target(format::B8G8R8A8, w, h)?;
    let rects = [
        ([0, 0, 1, h as i32], B),
        ([w as i32 - 1, 0, w as i32, h as i32], B),
        ([0, h as i32 - 1, w as i32, h as i32], B),
        (
            [
                w as i32 / 2,
                h as i32 / 2,
                w as i32 / 2 + 2,
                h as i32 / 2 + 2,
            ],
            B,
        ),
    ];
    frame(c, &scene(t, colour, &rects))?;
    Ok((c, t, scene_canvas(w, h, colour, &rects)))
}
fn shown(t: u64, want: &Canvas, fence: u64) -> R<u64> {
    let rec = expect(t, want, "presented pixels")?;
    let actual = expect(0, want, "current scanout pixels at source origin")?;
    ensure(u32_at(&rec, record::TARGET_WIDTH) == want.w
        && u32_at(&rec, record::TARGET_HEIGHT) == want.h,
        || "presented source dimensions changed".to_string())?;
    let source = u64_at(&rec, record::RESOURCE);
    let id = u64_at(&actual, record::RESOURCE);
    let m = modes()?;
    let selected=catalogue()?.current_mode().ok_or_else(||fail_msg("current mode absent".into()))?;
    let (dw,dh)=(selected.width,selected.height);
    let composed = u32_at(&rec, record::TARGET_WIDTH) != dw
        || u32_at(&rec, record::TARGET_HEIGHT) != dh;
    ensure(u32_at(&actual, record::FLAGS) & 1 == 1
        && u64_at(&actual, record::PRESENT_FENCE) == fence
        && u32_at(&actual, record::PRESENT_STATUS) == native_success()?
        && u32_at(&actual, record::TARGET_WIDTH) == dw
        && u32_at(&actual, record::TARGET_HEIGHT) == dh,
        || "scanout record lost display geometry or completed present".to_string())?;
    ensure(source != 0 && id != 0 && (source != id) == composed
        && u32_at(&rec, record::FLAGS) & 1 == u32::from(!composed)
        && u64_at(&actual, record::TARGET) == 0,
        || "presented source and actual scanout identities disagree".to_string())?;
    ensure(u64_at(&m, 64) == id, || "MODES binding differs from actual scanout".to_string())?;
    Ok(id)
}
fn expected_scale(native: bool, count: usize, index: usize) -> Option<u32> {
    if !(2..=10).contains(&count) || index>=count {return None;}
    if !native {return (count==2).then_some(index as u32+1);}
    let scaled=if count==2 {0} else {count-1};
    Some(if index==scaled {2} else {1})
}
fn valid_catalogue(native: bool, modes: &[(u32,u32,u32)]) -> bool {
    if !(2..=10).contains(&modes.len()) {return false;}
    if !native {return modes==[(1280,800,1),(2560,1600,2)];}
    for (i,&(w,h,scale)) in modes.iter().enumerate() {
        if w==0 || h==0 || Some(scale)!=expected_scale(native,modes.len(),i)
            || modes[..i].contains(&(w,h,scale)) {return false;}
        if scale==2 && (Some(w),Some(h))!=
            (modes[1].0.checked_mul(2),modes[1].1.checked_mul(2)) {return false;}
    }
    true
}
fn catalogue() -> R<abi::Modes> {
    let (r,m)=gpu::modes();
    ensure(r==0, || format!("MODES: {}",errno(r)))?;
    Ok(m)
}
fn target_modes() -> R<Vec<(u32, u32, u32)>> {
    Ok(catalogue()?.mode_list().map(|(_,m)|(m.width,m.height,m.scale)).collect())
}
pub fn modes_listed() -> CaseResult {
    let _case = begin()?;
    let m = modes()?;
    let c = caps()?;
    let expected=target_modes()?;
    ensure(valid_catalogue(c.backend==abi::backend::GK208,&expected),
        || format!("invalid mode catalogue: {expected:?}"))?;
    ensure(expected.iter().all(|&(w,h,_)|w<=c.max_width && h<=c.max_height),
        || "listed mode exceeds device extent".to_string())?;
    for (at, want) in [(0,1),(4,256),(8,expected.len() as u32),
        (16,c.max_width),(20,c.max_height)] {
        ensure(u32_at(&m,at)==want, || format!("MODES offset {at}: {} expected {want}",u32_at(&m,at)))?;
    }
    for (i,&(w,h,scale)) in expected.iter().enumerate() {
        let at=if i<2 {32+i*16} else {128+(i-2)*16};
        for (offset,want) in [(0,w),(4,h),(8,scale),(12,0)] {
            ensure(u32_at(&m,at+offset)==want, || format!("MODES offset {}: {} expected {want}",at+offset,u32_at(&m,at+offset)))?;
        }
    }
    let unused=128+expected.len().saturating_sub(2)*16;
    ensure(m[unused..].iter().all(|&b|b==0), || "MODES unused mode bytes changed".to_string())?;
    Ok(())
}
fn full(index: u32, w: u32, h: u32) -> CaseResult {
    let _case = begin()?;
    let (c, t, want) = setup(w, h, A)?;
    mode(index)?;
    let f = present(c, t)?;
    shown(t, &want, f)?;
    ensure(u32_at(&modes()?, 12) == index, || {
        "selected mode not published".to_string()
    })?;
    Ok(())
}
pub fn mode_1280x800() -> CaseResult {
    let (i,m)=catalogue()?.smallest_mode().ok_or_else(||fail_msg("smallest mode absent".into()))?;
    full(i,m.width,m.height)
}
pub fn mode_2560x1600() -> CaseResult {
    let (i,m)=catalogue()?.scale2_mode().ok_or_else(||fail_msg("scale-2 mode absent".into()))?;
    full(i,m.width,m.height)
}
pub fn scale_reported() -> CaseResult {
    let _case = begin()?;
    take()?;
    let native=caps()?.backend==abi::backend::GK208;
    let listed=target_modes()?;
    ensure(valid_catalogue(native,&listed), || format!("invalid mode catalogue: {listed:?}"))?;
    for index in 0..listed.len() {
        let expected=expected_scale(native,listed.len(),index)
            .ok_or_else(||fail_msg("mode scale rule absent".into()))?;
        mode(index as u32)?;
        let m = modes()?;
        let n = u32_at(&m, 12) as usize;
        ensure(n==index && u32_at(&m,if n<2 {32+n*16+8} else {128+(n-2)*16+8})==expected,
            || "current mode scale differs from independent mode rule".to_string())?;
    }
    Ok(())
}
pub fn scanout_bind() -> CaseResult {
    let _case = begin()?;
    let (c, t, w) = setup(73, 17, A)?;
    let fence = present(c, t)?;
    let id = shown(t, &w, fence)?;
    let m = modes()?;
    let n=u32_at(&m,12) as usize;
    let at=if n<2 {32+n*16} else {128+(n-2)*16};
    let (dw, dh) = (u32_at(&m, at), u32_at(&m, at + 4));
    let mut pixel = [0; 4];
    let mut rec = [0; record::SIZE];
    let ret = gpu::readback(0, [dw - 1, dh - 1, 1, 1], &mut pixel, 4, &mut rec);
    ensure(ret == 0 && pixel == 0xff181512u32.to_le_bytes()
        && u64_at(&rec, record::RESOURCE) == id
        && u64_at(&rec, record::PRESENT_FENCE) == fence,
        || "view remainder was not cleared on the confirmed scanout".to_string())?;
    Ok(())
}
/// Sources are the native scale-1 size; the display stays at the stage's mode, so on a
/// scale-2 stage the flip is composed and the end screen is the stage mode (gpu.json).
pub fn flip() -> CaseResult {
    let _case = begin()?;
    let (_,m)=catalogue()?.native_mode().ok_or_else(||fail_msg("native mode absent".into()))?;
    let (w,h)=(m.width,m.height);
    let (c, a, wa) = setup(w, h, A)?;
    let b = scanout_target(format::B8G8R8A8, w, h)?;
    frame(c, &scene(b, B, &[]))?;
    let wb = scene_canvas(w, h, B, &[]);
    let mut prior = 0;
    for (t, w) in [(a, &wa), (b, &wb), (a, &wa)] {
        let f = present(c, t)?;
        ensure(f > prior, || "flip fences did not advance".to_string())?;
        shown(t, w, f)?;
        prior = f;
    }
    Ok(())
}
pub fn present_completion() -> CaseResult {
    let _case = begin()?;
    let (c, t, w) = setup(47, 13, A)?;
    let draw = frame(c, &scene(t, A, &[]))?;
    let f = present(c, t)?;
    ensure(f > draw, || {
        "present fence did not order after rendering".to_string()
    })?;
    expect(t, &scene_canvas(w.w, w.h, A, &[]), "presented source")?;
    let rec = expect(0, &scene_canvas(w.w, w.h, A, &[]), "completed present")?;
    ensure(u64_at(&rec, record::PRESENT_FENCE) == f, || {
        "record lost completion fence".to_string()
    })?;
    Ok(())
}
pub fn present_owner_only() -> CaseResult {
    let _case = begin()?;
    let c = context()?;
    let t = scanout_target(format::B8G8R8A8, 13, 7)?;
    let want = scene_canvas(13, 7, A, &[]);
    frame(c, &scene(t, A, &[]))?;
    ensure(gpu::present(c, t).0 == -abi::errno::EPERM, || {
        "non-owner present accepted".to_string()
    })?;
    take()?;
    // Root may choose the first mode while the display has no owner, so the process that
    // must be refused is another one than the owner.
    let other = spawn(|_| {
        let r = unsafe { gpu::call(abi::op::SET_MODE, core::ptr::null_mut(), 0) };
        if r == -abi::errno::EPERM { Ok(()) } else { Err(format!("non-owner SET_MODE: {}", errno(r))) }
    })?;
    other.done()?;
    let f = present(c, t)?;
    shown(t, &want, f)?;
    Ok(())
}
pub fn readback_presented() -> CaseResult {
    let _case = begin()?;
    let (c, a, wa) = setup(73, 17, A)?;
    let f = present(c, a)?;
    let b = scanout_target(format::B8G8R8A8, 73, 17)?;
    frame(c, &scene(b, B, &[]))?;
    let rec = expect(b, &scene_canvas(73, 17, B, &[]), "unpresented frame")?;
    ensure(u32_at(&rec, record::FLAGS) & 1 == 0, || {
        "drawing another target changed the completed scanout".to_string()
    })?;
    shown(a, &wa, f)?;
    Ok(())
}
fn child_error(e: CaseError) -> String {
    format!("{e:?}")
}
pub fn takeover_giveback() -> CaseResult {
    let _case = begin()?;
    let (c, t, w) = setup(73, 17, A)?;
    let f = present(c, t)?;
    let id = shown(t, &w, f)?;
    let list=catalogue()?;
    let (low,_)=list.smallest_mode().ok_or_else(||fail_msg("smallest mode absent".into()))?;
    let (high,_)=list.scale2_mode().ok_or_else(||fail_msg("scale-2 mode absent".into()))?;
    mode(low)?;
    let kid = spawn(move |_| {
        (|| -> CaseResult {
            let (c, t, w) = setup(73, 17, B)?;
            mode(high)?;
            shown(t, &w, present(c, t)?)?;
            back()?;
            Ok(())
        })()
        .map_err(child_error)
    })?;
    kid.done()?;
    let rec = expect(0, &w, "owner restore")?;
    ensure(
        u64_at(&rec, record::RESOURCE) == id && u32_at(&modes()?, 12) == low,
        || "give-back lost target or mode".to_string(),
    )?;
    Ok(())
}
fn nested() -> CaseResult {
    let (c, t, w) = setup(31, 9, A ^ (u32_at(&modes()?, 24) << 8))?;
    present(c, t)?;
    let d = u32_at(&modes()?, 24);
    if d == 4 {
        let kid = spawn(|_| {
            let ret = unsafe { libbreenix::syscall::raw::syscall0(libbreenix::syscall::nr::TAKE_OVER_DISPLAY) } as i64;
            if ret == -EBUSY {
                Ok(())
            } else {
                Err(format!("fifth owner returned {ret}"))
            }
        })?;
        kid.done()?;
        ensure(u32_at(&modes()?, 24) == 4, || {
            "refused fifth push changed depth".to_string()
        })?;
    } else {
        ensure(d < 4, || format!("stack depth {d}"))?;
        let kid = spawn(|_| nested().map_err(child_error))?;
        kid.done()?;
        expect(0, &w, "nested owner restored in order")?;
        ensure(u32_at(&modes()?, 24) == d, || {
            "pop did not restore depth".to_string()
        })?;
    }
    back()?;
    Ok(())
}
pub fn ownership_stack() -> CaseResult {
    let _case = begin()?;
    nested()?;
    // Whole-screen owners also stack, with independent pixels behind each binding, and an
    // owner that exits without giving back is popped as one that gives back is.
    for exits in [false, true] {
        // Give each scenario its own outer owner, releasing its targets when the process exits.
        let owner = spawn(move |_| {
            (|| -> CaseResult {
                take()?;
                pane_frame(A)?;
                let original = pane_pixel(A)?;
                let kid = spawn(move |_| {
                    (|| -> CaseResult {
                        take()?;
                        pane_frame(B)?;
                        ensure(pane_pixel(B)? != original, || "nested panes shared a resource".to_string())?;
                        if !exits { back()?; }
                        Ok(())
                    })().map_err(child_error)
                })?;
                kid.done()?;
                // Exit restoration is performed by the render thread.
                let mut restored = false;
                for _ in 0..100 {
                    if u32_at(&modes()?, 24) == 1 && pane_pixel(A).is_ok_and(|id| id == original) {
                        restored = true;
                        break;
                    }
                    let _ = libbreenix::time::sleep_ms(10);
                }
                ensure(restored, || "nested framebuffer give-back lost the saved pixels or binding".to_string())?;
                back()?;
                Ok(())
            })().map_err(child_error)
        })?;
        owner.done()?;
    }
    Ok(())
}
/// Show the whole screen in `colour`: a scanout target of the current mode, cleared and
/// presented, as a framebuffer owner's flush showed its pane. The process keeps it until it
/// exits.
fn pane_frame(colour: u32) -> CaseResult {
    let selected=catalogue()?.current_mode().ok_or_else(||fail_msg("current mode absent".into()))?;
    let (w,h)=(selected.width,selected.height);
    let c = gpu::context_create().map_err(|e| fail_msg(format!("CONTEXT_CREATE: {}", errno(e))))?;
    let t = scanout_target(format::B8G8R8A8, w, h)?;
    frame(c, &scene(t, colour, &[]))?;
    let (r, p) = gpu::present(c, t);
    ensure(r == 0 && p.fence != 0 && p.answer == native_success()?,
        || format!("PRESENT: {} fence={} answer={:#x}", errno(r), p.fence, p.answer))?;
    wait_ok(c, p.fence, 2_000)
}
fn pane_pixel(colour: u32) -> R<u64> {
    let mut px = [0; 4];
    let mut rec = [0; record::SIZE];
    let r = gpu::readback(0, [0, 0, 1, 1], &mut px, 4, &mut rec);
    ensure(r == 0 && u32::from_le_bytes(px) == colour && u32_at(&rec, record::FLAGS) & 1 == 1,
        || format!("framebuffer readback: {} pixel {:#x}, wanted {colour:#x}", errno(r), u32::from_le_bytes(px)))?;
    Ok(u64_at(&rec, record::RESOURCE))
}
/// The kernel's screen after the display came back (ruling F25): the screen console redrew
/// its frame into the kernel's scanout target, which MODES names as the console's resource
/// and the binding of scanout 0, and which reads back from the device identical to the
/// console's shadow and to its font oracle (`/proc/console/check`).
fn kernel_screen_shown() -> CaseResult {
    let identical = |text: &str| {
        text.lines().any(|l| l == "console check: shadow and screen identical")
            && text.lines().any(|l| l.starts_with("console frame: ") && l.ends_with(" complete"))
            && text.lines().any(|l| l.starts_with("console oracle: ") && l.ends_with(" mismatches=0"))
    };
    let mut text = String::new();
    for _ in 0..40 {
        text = std::fs::read_to_string("/proc/console/check")
            .map_err(|e| fail_msg(format!("console check: {e}")))?;
        if identical(&text) {
            break;
        }
        let _ = libbreenix::time::sleep_ms(50);
    }
    ensure(identical(&text), || format!("restored kernel screen did not read back identical: {text}"))?;
    let m = modes()?;
    ensure(u64_at(&m, 88) != 0, || "panic console atlas was not uploaded".to_string())?;
    let console = u64_at(&m, 72);
    ensure(console != 0 && u64_at(&m, 64) == console && u32_at(&m, 28) == 1, || {
        format!("scanout 0 is resource {} (known {}), the kernel's screen is {console}", u64_at(&m, 64), u32_at(&m, 28))
    })?;
    ensure(
        text.lines().any(|l| {
            l.starts_with("console scanout: ")
                && l.contains(&format!(" of resource {console} bound to scanout 0"))
                && l.ends_with("transferred back from the device")
        }),
        || format!("the console's read-back is not of resource {console}: {text}"),
    )
}
/// After a retake, before presenting: the current scanout is the kernel's screen.
fn kernel_screen_bound() -> CaseResult {
    let m = modes()?;
    ensure(u64_at(&m, 88) != 0, || "panic console atlas was not uploaded".to_string())?;
    let mut px = [0u8; 4];
    let mut rec = [0u8; record::SIZE];
    let r = gpu::readback(0, [0, 0, 1, 1], &mut px, 4, &mut rec);
    ensure(r == 0, || format!("scanout readback: {}", errno(r)))?;
    ensure(
        u64_at(&rec, record::RESOURCE) == u64_at(&m, 72) && u32_at(&rec, record::FLAGS) & 1 == 1,
        || "restored screen is not the kernel's screen".to_string(),
    )
}
pub fn console_restored() -> CaseResult {
    let _case = begin()?;
    let (c, t, _) = setup(73, 17, A)?;
    present(c, t)?;
    let before = u64_at(&modes()?, 80);
    back()?;
    kernel_screen_shown()?;
    take()?;
    ensure(u64_at(&modes()?, 80) > before, || {
        "return to kernel did not present its screen".to_string()
    })?;
    kernel_screen_bound()
}
pub fn firmware_handoff() -> CaseResult {
    let _case = begin()?;
    take()?;
    let before = modes()?;
    ensure(
        u64_at(&before, 96) == 1 && u64_at(&before, 120) == 0,
        || "kernel wrote firmware framebuffer after GPU handoff".to_string(),
    )?;
    back()?;
    kernel_screen_shown()?;
    take()?;
    kernel_screen_bound()?;
    let after = modes()?;
    value("handoff", u64_at(&after, 96) as i64, "", Some((1, 1)));
    ensure(
        u64_at(&after, 96) == 1 && u64_at(&after, 120) == 0,
        || "GPU console restore wrote firmware pixels".to_string(),
    )?;
    Ok(())
}
pub fn mode_change_content() -> CaseResult {
    let _case = begin()?;
    let list=catalogue()?;
    let (low,l)=list.smallest_mode().ok_or_else(||fail_msg("smallest mode absent".into()))?;
    let (high,h)=list.scale2_mode().ok_or_else(||fail_msg("scale-2 mode absent".into()))?;
    let (c, a, wa) = setup(l.width, l.height, A)?;
    let b = scanout_target(format::B8G8R8A8, h.width, h.height)?;
    frame(c, &scene(b, B, &[]))?;
    let wb = scene_canvas(h.width, h.height, B, &[]);
    for (i, t, w) in [(low, a, &wa), (high, b, &wb), (low, a, &wa)] {
        mode(i)?;
        shown(t, w, present(c, t)?)?;
    }
    Ok(())
}
pub fn fault_skip_flush() -> CaseResult {
    let _case = begin()?;
    let m=catalogue()?.current_mode().ok_or_else(||fail_msg("current mode absent".into()))?;
    let (c, t, w) = setup(m.width, m.height, A)?;
    present(c, t)?;
    arm(25, 0)?;
    let (r, p) = gpu::present(c, t);
    ensure(
        r == -EIO && p.answer == 0 && p.fence == 0 && fired(25) == 1,
        || {
            format!(
                "omitted flush returned {} answer {} fence {} fired {}",
                errno(r),
                p.answer,
                p.fence,
                fired(25)
            )
        },
    )?;
    let mut a = abi::Readback {
        target: 0,
        width: 1,
        height: 1,
        stride: 4,
        ..abi::Readback::ZERO
    };
    let mut px = [0u8; 4];
    let mut rec = [0u8; record::SIZE];
    a.pixels = px.as_mut_ptr() as u64;
    a.pixels_len = 4;
    a.record = rec.as_mut_ptr() as u64;
    let r = gpu::call_with(abi::op::READBACK, &mut a);
    ensure(r == -EIO && a.reason == 10, || {
        "omitted flush was accepted as known scanout".to_string()
    })?;
    // The binding is deliberately unknown: PRESENT must repair it before READBACK.
    let (ret, recovered) = gpu::present(c, t);
    ensure(ret == 0 && recovered.answer == native_success()? && recovered.fence != 0,
        || format!("recovery PRESENT: {} answer {:#x}", errno(ret), recovered.answer))?;
    wait_ok(c, recovered.fence, 0)?;
    shown(t, &w, recovered.fence)?;
    Ok(())
}
pub fn fault_wrong_scanout() -> CaseResult {
    let _case = begin()?;
    let m=catalogue()?.current_mode().ok_or_else(||fail_msg("current mode absent".into()))?;
    let (c, a, wa) = setup(m.width, m.height, A)?;
    let b = scanout_target(format::B8G8R8A8, m.width, m.height)?;
    frame(c, &scene(b, B, &[]))?;
    let wb = scene_canvas(m.width, m.height, B, &[]);
    let f = present(c, a)?;
    let aid = shown(a, &wa, f)?;
    let brec = expect(b, &wb, "other target")?;
    let bid = u64_at(&brec, record::RESOURCE);
    arm(26, 0)?;
    // This present intentionally installs the wrong resource; observe it below.
    let (ret, wrong) = gpu::present(c, a);
    ensure(ret == 0 && wrong.answer == native_success()? && wrong.fence != 0,
        || format!("wrong-scanout PRESENT: {} answer {:#x}", errno(ret), wrong.answer))?;
    wait_ok(c, wrong.fence, 0)?;
    let actual = expect(0, &wb, "wrong binding pixels")?;
    let requested = expect(a, &wa, "requested remains offscreen")?;
    ensure(
        fired(26) == 1
            && aid != bid
            && u64_at(&actual, record::RESOURCE) == bid
            && u32_at(&requested, record::FLAGS) & 1 == 0,
        || "wrong scanout did not differ from intended target".to_string(),
    )?;
    shown(a, &wa, present(c, a)?)?;
    Ok(())
}
