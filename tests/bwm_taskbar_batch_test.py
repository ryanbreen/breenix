"""Execute the production taskbar paint with a submission-counting LCD renderer."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from bwm_look_source import LOOK
from gt710_gr_live_unwind_test import item
ROOT = Path(__file__).resolve().parents[1]

class TaskbarBatch(unittest.TestCase):
    def test_taskbar_keeps_lcd_pixels_without_per_glyph_submissions(self):
        import os
        source=Path(os.environ.get('BWM_CHROME_SOURCE',ROOT/'userspace/programs/src/bwm/chrome.rs'))
        chrome = source.read_text()
        draw = '\n'.join(item(chrome, name) for name in ['\nfn clock_layout<', 'pub(super) fn draw_taskbar(', '\nfn draw_runs(', '\nfn text_top(']).replace('pub(super)', '')
        fixture = LOOK + r"""
use std::collections::BTreeMap;
type Color=u32;
fn rgb(c:look::Rgb)->Color{u32::from_be_bytes([0,c[0],c[1],c[2]])<<8}
/// A glyph's ink starts a pixel after its pen and fills the next six.
fn ink(t:&[u8],_:f32,_:&mut Option<CachedFont>)->(i32,i32){if t.is_empty(){(0,0)}else{(1,(t.len()*ui().cell_w) as i32-1)}}
fn text_size(logical:f32)->f32{logical}
struct Ui{cell_h:usize,cell_w:usize}
fn ui()->Ui{Ui{cell_h:16,cell_w:8}}
fn px(n:usize)->usize{n} fn pxi(n:i32)->i32{n}
#[derive(Clone,Copy)]struct Clip{x:i32,y:i32,w:u32,h:u32}
struct Surface{pixels:BTreeMap<(i32,i32),u32>,submits:usize}
impl Surface{fn batch(&mut self,f:impl FnOnce(&mut Self)){let before=self.submits;f(self);self.submits=before+1;}fn width(&self)->usize{640}fn clip(&self)->Clip{Clip{x:0,y:0,w:640,h:480}}}
struct CachedFont;
struct Metrics{ascender:f32}impl CachedFont{fn metrics(&self,size:f32)->Metrics{Metrics{ascender:size}}}
fn fill_bar(f:&mut Surface,y0:usize,y1:usize,c:look::Rgb){fill_rect(f,0,y0 as i32,640,y1-y0,rgb(c));}
fn fill_rect(f:&mut Surface,x:i32,y:i32,w:usize,h:usize,c:Color){f.submits+=1;for yy in y..y+h as i32{for xx in x..x+w as i32{f.pixels.insert((xx,yy),c);}}}
fn glyph(f:&mut Surface,b:u8,x:i32,y:i32,c:Color){for yy in 0..8{for xx in 0..6{f.pixels.insert((x+xx,y+yy),c+(b as u32)*3+(xx as u32)%3);}}}
fn draw_text_at(f:&mut Surface,t:&[u8],x:i32,y:i32,c:Color,_:Option<&mut CachedFont>){for(i,b)in t.iter().enumerate(){f.submits+=1;glyph(f,*b,x+8*i as i32,y,c);}}
/// How wide a 1 is: 8 like the other digits, or less in a font whose digits differ.
static ONE:std::sync::atomic::AtomicI32=std::sync::atomic::AtomicI32::new(8);
mod ttf_font{
 use super::*;
 pub fn text_width_bytes(_:&mut CachedFont,t:&[u8],_:f32)->i32{t.iter().map(|&b|if b==b'1'{ONE.load(std::sync::atomic::Ordering::Relaxed)}else{8}).sum()}
 pub struct TextRun<'a>{pub bytes:&'a[u8],pub x:i32,pub y:i32,pub size:f32,pub fg:Color,pub clip:Clip}
 pub fn draw_runs(_:&mut Surface,_:&mut CachedFont,_:&[TextRun<'_>]){panic!("the bar's text lost its LCD subpixels at scale one")}
 pub fn draw_runs_subpixel(f:&mut Surface,_:&mut CachedFont,r:&[TextRun<'_>]){f.submits+=1;for r in r{assert_eq!(r.size,look().label_size);assert_eq!((r.clip.x,r.clip.y,r.clip.w,r.clip.h),(0,0,640,480));for(i,b)in r.bytes.iter().enumerate(){glyph(f,*b,r.x+8*i as i32,r.y,r.fg);}}}
}
DRAW
fn main(){
 let look=look();
 let (bar,edge,inset)=(look.taskbar_height,look.taskbar_height-look.bar_line,look.bar_inset as i32);
 let label=text_top((0,edge as i32),look.label_size,&Some(CachedFont));
 for text in [&b"12:34:56 ET"[..],&b""[..]]{
 let mut reference=Surface{pixels:BTreeMap::new(),submits:0};
 fill_bar(&mut reference,0,edge,look.taskbar);fill_bar(&mut reference,edge,bar,look.taskbar_edge);
 // The name's ink starts the inset in from the left, and the clock's ends it in from the right.
 draw_text_at(&mut reference,look::NAME,inset-1,label,rgb(look.taskbar_text),None);
 if !text.is_empty(){draw_text_at(&mut reference,text,640-text.len() as i32*8+1-inset,label,rgb(look.taskbar_text),None);}
 let mut actual=Surface{pixels:BTreeMap::new(),submits:0};
 draw_taskbar(&mut actual,text,&mut Some(CachedFont));
 assert_eq!(actual.pixels,reference.pixels,"LCD pixels and placement changed");
 assert!(actual.submits<=2,"taskbar queued {} draws before scene admission",actual.submits);
 }
 // The hour gains a digit, and narrow digits come and go: each colon and AM stay, and so do the columns.
 ONE.store(4,std::sync::atomic::Ordering::Relaxed);
 let fixed=|text:&'static [u8]|{let (pieces,columns)=clock_layout(640,text,&mut Some(CachedFont));
  (pieces.into_iter().filter(|(_,p)|!p[0].is_ascii_digit()).collect::<Vec<_>>(),columns)};
 for text in [&b"10:00:00 AM ET"[..],b"11:11:11 AM ET",b"1:11:11 AM ET"]{assert_eq!(fixed(text),fixed(b"9:59:59 AM ET"));}
}
""".replace('DRAW',draw)
        with tempfile.TemporaryDirectory() as tmp:
            p=Path(tmp);(p/'check.rs').write_text(fixture)
            priority=['taskpolicy','-b'] if sys.platform=='darwin' else []
            subprocess.run(priority+['rustc','--edition=2021','-Dwarnings',str(p/'check.rs'),'-o',str(p/'check')],check=True)
            subprocess.run([str(p/'check')],check=True)

if __name__=='__main__': unittest.main()
