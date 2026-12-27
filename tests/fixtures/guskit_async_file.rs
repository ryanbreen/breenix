#[cfg(test)] mod check {
use std::{path::{Path,PathBuf}, sync::{Mutex,Condvar}};
#[allow(dead_code)] #[path="CANVAS_PATH"] mod canvas;
#[allow(dead_code)] #[path="FILES_PATH"] mod files;
// SCENE
mod libbreenix {
    #[allow(dead_code)] #[path="ATOMIC_PATH"] pub mod atomic_file;
    pub mod input {pub mod abi {pub fn advance_watermark(_:u64,serial:u64)->u64 {serial}}}
    pub mod window {pub mod abi {pub type Rect=crate::check::Clip;}}
}
use canvas::{Canvas,History};
use libcollab::wire;
mod cursors {use super::Clip;pub fn overlap(a:Clip,_:Clip)->Clip {a}}
/// One line on bare paper.
fn line()->Drawing {let mut d=Drawing::default();let look=wire::Look{width:1,line:Some(wire::Paint{texture:0,color:[12,34,56]}),inside:None,edge:None};d.act_alone(&wire::DrawOp::Shape{gesture:1,tool:2,look,points:[(7,5),(9,8)].into()});d}
#[derive(Default)] struct Observation {commits:Vec<(u64,String)>,entered:bool,release:bool}
static OBS: Mutex<Observation> = Mutex::new(Observation{commits:Vec::new(),entered:false,release:false});
static TEST: Mutex<()> = Mutex::new(());
static WAKE: Condvar = Condvar::new();
fn block_io() {
    let mut obs=OBS.lock().unwrap();obs.entered=true;WAKE.notify_all();
    while !obs.release {obs=WAKE.wait(obs).unwrap();}
}
fn blocked_read(path:&Path)->std::io::Result<Vec<u8>> {block_io();std::fs::read(path)}
mod save_barrier {
    use super::libbreenix::atomic_file::{save_with,Operations,SaveResult};
    pub fn save(ops:&mut impl Operations,path:&std::path::Path,bytes:&[u8])->SaveResult {
        super::block_io();save_with(ops,path,bytes)
    }
}
// FILE_IO_MODULE
// Nothing moves on these canvases.
mod living {pub fn cover(rects:Vec<super::Clip>,_:usize)->Vec<super::Clip> {rects}}
#[derive(Default)] struct Living {frames:Vec<Clip>}
impl Living {fn advance(&mut self,_:Instant)->bool {false}}
impl App {fn moving(&self)->Vec<Clip> {vec![]} fn wobble(&mut self,_:Instant)->Option<Clip> {None}}
struct Jiggle;
impl Jiggle {fn wake(&self,_:Instant)->Option<std::time::Duration> {None}}
use std::time::Instant;
// One drawing is open, in a tab of its own, and no copies of unsaved work are kept.
struct Page {id:u32}
struct Tabs {saves:u32}
impl Tabs {fn at(&self,id:u32)->Option<usize> {(id==1).then_some(0)}}
struct Keeper;
impl Keeper {fn check(&mut self) {}}
impl App {
    fn page(&self)->Page {Page{id:1}}
    fn show_file(&mut self,_:&Path)->bool {false}
    fn new_page(&mut self,_:bool)->bool {true}
    fn set_message(&mut self,_:usize,message:String) {self.message=message}
    fn has_saved(&mut self,_:usize,path:PathBuf,clean:[u8;32],known:file_io::Known) {(self.file,self.clean,self.known)=(Some(path),clean,Some(known))}
}
struct App {
    tabs:Tabs,keeper:Keeper,
    living:Living,jiggle:Jiggle,
    history:History<Drawing>,clean:[u8;32],file:Option<PathBuf>,message:String,damage:Option<Clip>,tree_stale:bool,
    // FILE_IO_FIELD
}
impl App {
    fn canvas(&self)->&Drawing {self.history.canvas()}
    fn dirty(&self)->bool {self.canvas().state()!=self.clean}
    // FILE_METHODS
}
#[derive(Clone,Copy)] pub struct Clip {x:i32,y:i32,w:i32,h:i32}
impl Clip {fn new(x:i32,y:i32,w:i32,h:i32)->Self {Self{x,y,w,h}} fn is_empty(&self)->bool {self.w<=0||self.h<=0}}
struct MenuBar;struct CachedFont;
#[derive(Debug)] struct Error;
impl std::fmt::Display for Error {fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str("refused")}}
#[derive(PartialEq)] enum Handled {Redraw}
#[allow(dead_code)] struct Delivered {serial:u64,time_ns:u64,clicks:u8,event:Event}
impl Delivered {fn from_raw(r:&abi::WindowEvent)->Self {Self{serial:r.serial,time_ns:0,clicks:0,event:Event::FontChanged}}}
mod abi {pub struct WindowEvent {pub serial:u64}}
struct FontWatcher;
impl FontWatcher {fn poll(&self)->Result<Option<()>,()> {Ok(None)}}
// The production deliver method also has a font event literal.
struct Event;
#[allow(non_upper_case_globals)] impl Event {const FontChanged:Self=Self;}
struct Window {handled:u64,since_pixel:Vec<(u64,Handled)>,font_watcher:FontWatcher,held:u64,tree:String,fail:bool}
struct Acquired {replay_full:bool,replay:Vec<Clip>}
impl Window {
    fn deliver_clock(&mut self,_:&mut dyn FnMut(&Delivered)->Handled)->usize {0}
    // DELIVER
    fn width(&self)->u32 {80} fn height(&self)->u32 {60} fn tree_reader_count(&self)->u64 {0}
    fn acquire(&mut self,_:u64)->Result<Acquired,Error> {
        if self.fail {return Err(Error)} self.held=self.handled;Ok(Acquired{replay_full:false,replay:vec![]})
    }
    fn surface(&mut self)->Result<&mut Self,Error> {Ok(self)}
    fn commit(&mut self,_:&[Clip])->Result<(),Error> {
        OBS.lock().unwrap().commits.push((self.held,self.tree.clone()));Ok(())
    }
}
fn render(win:&mut Window,app:&mut App,_:&MenuBar,_:&mut Option<CachedFont>,_:f32)->Result<(),String> {
    win.tree=app.message.clone();Ok(())
}
fn publish(win:&mut Window,app:&App,_:&MenuBar,_:f32) {assert_eq!(win.tree,app.message)}
// PRESENT_FRAME
fn frame(win:&mut Window,app:&mut App) {
    let menu=MenuBar;let mut font=None;let font_size=14.0;let redraw=true;
    // FRAME
    assert!(!presentation_failed);
}
fn complete(app:&mut App) {
    // POLL
    // BUSY_CHECK
}
fn scenario(open:bool,save_as:bool) {
    let _guard=TEST.lock().unwrap_or_else(|e|e.into_inner());
    *OBS.lock().unwrap()=Observation::default();
    let dir=std::env::temp_dir().join(format!("guskit-async-{}-{open}-{save_as}",std::process::id()));std::fs::create_dir(&dir).unwrap();
    let path=dir.join("drawing.png");let image=line();
    let encoded=files::encode("drawing.png",&image,files::Look{at:(0,0),zoom:256},files::Picture::Whole).unwrap();std::fs::write(&path,&encoded).unwrap();
    let expected=image.state();
    let ui=std::thread::spawn(move || {
        let blank=Drawing::default();
        let mut app=App{tabs:Tabs{saves:0},keeper:Keeper,living:Living::default(),jiggle:Jiggle,clean:blank.state(),history:History::new(if open {blank} else {image}),file:Some(path.clone()),message:String::new(),damage:None,tree_stale:true,
            // FILE_IO_INIT
        };
        let mut win=Window{handled:0,since_pixel:vec![],font_watcher:FontWatcher,held:0,tree:String::new(),fail:false};
        win.deliver(&[abi::WindowEvent{serial:41}],&mut |_| {
            if open {app.open_file(path.clone())} else if save_as {let seen=versions::Stat::of(&path).unwrap().seen();app.save_to(Some(path.clone()),Over::Replace(seen),Picture::Whole)} else {app.save()}
            Handled::Redraw
        });
        // A refused presentation must not let pending I/O escape.
        win.fail=true;assert!(present_frame(&mut win,&mut app,&MenuBar,&mut None,14.0,true,Vec::new()).is_err());
        assert!(!OBS.lock().unwrap().entered);win.fail=false;
        frame(&mut win,&mut app);
        // A second save during I/O must be refused visibly, not replace the job.
        if !open {app.save();assert!(app.message.contains("progress"),"second save was silently lost: {}",app.message);}
        let deadline=std::time::Instant::now()+std::time::Duration::from_secs(10);
        loop {assert!(std::time::Instant::now()<deadline,"file completion did not reach the UI");complete(&mut app);if app.message!="Saving"&&app.message!="Loading"&&!app.message.contains("progress") {break} std::thread::yield_now();}
        assert!(!app.dirty());assert_eq!(app.canvas().state(),expected);
        if !open {assert_eq!(app.message,"Saved");assert_eq!(std::fs::read(&path).unwrap(),encoded)}
        else {assert!(app.message.is_empty())}
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    });
    let mut obs=OBS.lock().unwrap();
    let (next,timeout)=WAKE.wait_timeout_while(obs,std::time::Duration::from_secs(10),|s|!s.entered).unwrap();
    obs=next;assert!(!timeout.timed_out(),"file operation never reached its I/O boundary");
    let committed=obs.commits.clone();obs.release=true;WAKE.notify_all();drop(obs);
    let joined=ui.join();
    assert!(committed.iter().any(|(serial,status)|*serial==41&&status==if open {"Loading"}else{"Saving"}),
        "file I/O started before the requesting input's busy frame committed: {committed:?}");
    joined.unwrap();
}
#[test] fn blocked_save() {scenario(false,false)}
#[test] fn blocked_save_as() {scenario(false,true)}
#[test] fn blocked_open() {scenario(true,false)}
}
