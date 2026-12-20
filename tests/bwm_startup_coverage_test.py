"""The first atlas batch covers future clock ticks and surviving window chrome."""
from pathlib import Path
import unittest
from gt710_gr_live_unwind_test import item
from bwm_look_source import LOOK
from suite_collection_test import run_rust
ROOT=Path(__file__).resolve().parents[1]
class StartupCoverage(unittest.TestCase):
    def test_clock_and_surviving_titles_share_the_first_batch(self):
        source=(ROOT/'userspace/programs/src/bwm.rs').read_text()
        body=item(source,'            if let Some(font) = font.as_mut() {')
        helper=ROOT/'userspace/programs/src/bwm/startup_prepare.rs'
        prepare=item((ROOT/'userspace/programs/src/bwm/chrome.rs').read_text(),'pub(super) fn prepare_text(').replace('pub(super) ','')
        run_rust(self, LOOK+r'''
use std::collections::BTreeSet;
#[path="@HELPER@"] pub mod startup_prepare;
mod ttf_font{pub type Error=String;}type CachedFont=Font;
fn pxi(n:i32)->i32{n*2}fn text_size(logical:f32)->f32{logical*2.0}
struct Font{seen:Vec<(u32,BTreeSet<u8>)>}
impl Font{fn prepare(&mut self,texts:&[&[u8]],size:f32,lcd:bool)->Result<(),String>{
 assert_eq!(lcd,look::lcd_text(2));
 self.seen.push((size.to_bits(),texts.iter().flat_map(|s|s.iter()).copied().collect()));Ok(())
}}
@PREPARE@
#[test]fn first_batch(){
 let clock_text=*b"00:00:00 ET";
 let startup_titles=vec![b"Terminal".as_slice(),b"WM client 11".as_slice()];
 assert_eq!(startup_titles.len(),2);
 let mut font=Some(Font{seen:Vec::new()});
 @BODY@
 // One batch for each size: the bars' labels, then the titles.
 let font=font.unwrap();assert_eq!(font.seen.len(),2);
 // The bars draw the look's own text (the desktop's name and a clock's characters) and the titles.
 let labels=[look::CHROME_TEXT.concat(),b"TerminalWM client 11".to_vec()].concat();
 for (size,text) in [(look().label_size,&labels[..]),(look().title_size,b"TerminalWM client 11")]{
  let (_,seen)=font.seen.iter().find(|(bits,_)|*bits==text_size(size).to_bits()).expect("a chrome size was not prepared");
  for b in text{assert!(seen.contains(b),"cold startup coverage for {} at {size}",*b as char);}
 }
}
'''.replace('@HELPER@',str(helper)).replace('@BODY@',body).replace('@PREPARE@',prepare))
if __name__=='__main__':unittest.main()
