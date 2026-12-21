//! The former scrollbar doctest's exact four pixels, now from device readback.
use crate::*;
pub fn run()->CaseResult {
    let scale=super::ui_scale();
    let (win_w,win_h)=(320,240);
    let mut bar=ScrollBar::new(Rect::new(win_w-ScrollBar::DEFAULT_WIDTH,0,ScrollBar::DEFAULT_WIDTH,win_h),600,win_h);
    bar.scroll(-2);ensure(bar.offset()==80,"14.3","scrollbar example offset is not 80")?;
    bar.update(&InputState::from_raw(0,0,0,0,0));
    let fb=super::ui_frame(win_w as usize,win_h as usize);
    let theme=Theme::fixture();
    bar.draw(&mut fb.fb(),&theme);
    let (track,thumb)=([theme.scroll_track.r,theme.scroll_track.g,theme.scroll_track.b],
        [theme.scroll_thumb.r,theme.scroll_thumb.g,theme.scroll_thumb.b]);
    for (y,rgb) in [(20,track),(40,thumb),(120,thumb),(140,track)] {
        ensure(fb.rgb((win_w-6) as usize*scale,y*scale)==rgb,"14.3",format!("scrollbar example pixel at y={y}"))?;
    }
    Ok(())
}
