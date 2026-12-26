#![cfg(test)]
// Extracted versions use different subsets of the recorder API and model fields.
#![allow(dead_code)]
// The fixture records app GPU calls; libbui Rect, text sizing and semantic nodes
// are production code. Document/session I/O is outside this layout check.
use libbui::{Rect, Theme};
use libgfx_real::surface::Rect as Clip;
use libgfx_real::bitmap_font::RasterHeight;
use std::path::PathBuf;
extern crate libgfx as libgfx_real;
mod breengel { pub mod tree { pub use libbui::tree::*; } }
mod libgfx {
    pub use libgfx_real::surface;
    pub mod blit {
        pub fn blit_scaled(dst: &mut super::super::Surface, src: &super::super::Surface, x:i32, y:i32, n:i32) {
            dst.rects.push([x as i64,y as i64,src.width as i64*n as i64,src.height as i64*n as i64]);
            for sy in 0..src.height { for sx in 0..src.width { for dy in 0..n { for dx in 0..n {
                dst.put_pixel((x+sx as i32*n+dx) as usize,(y+sy as i32*n+dy) as usize,src.pixels[sy*src.width+sx]);
            }}}}
        }

        /// No material here is in as many pieces as take a veil.
        pub fn blit_over(_: &mut super::super::Surface, _: &super::super::Surface, _: i32, _: i32) { unreachable!() }
        pub fn blit_over_parts(_: &mut super::super::Surface, _: &super::super::Surface, _: &[(super::super::Clip,(i32,i32))]) { unreachable!() }
        pub fn blit_parts(dst: &mut super::super::Surface, src: &super::super::Surface, parts: &[(super::super::Clip,(i32,i32))], n:i32) {
            for &(r,(sx,sy)) in parts {
                dst.rects.push([r.x as i64,r.y as i64,r.w as i64,r.h as i64]);
                for y in 0..r.h {for x in 0..r.w {dst.put_pixel((r.x+x) as usize,(r.y+y) as usize,src.pixels[(sy+y/n) as usize*src.width+(sx+x/n) as usize])}}
            }
        }
        pub fn blit(dst: &mut super::super::Surface, src: &super::super::Surface, x: i32, y: i32) {
            dst.rects.push([x as i64, y as i64, src.width as i64, src.height as i64]);
            for sy in 0..src.height { for sx in 0..src.width {
                dst.put_pixel(sx + x as usize, sy + y as usize, src.pixels[sy*src.width+sx]);
            }}
        }
    }
    pub mod smooth {
        pub fn disc(f:&mut super::super::Surface,x:i32,y:i32,d:i32,c:super::super::Color) {super::super::shapes::fill_rect(f,x,y,d,d,c)}
        pub fn rounded_rect(f:&mut super::super::Surface,x:i32,y:i32,w:i32,h:i32,_:i32,c:super::super::Color) {super::super::shapes::fill_rect(f,x,y,w,h,c)}
    }
}
// LOOK_MODULE
fn chrome()->&'static look::Look {look::active()}
use libgfx_real::color::Color;
struct Surface {
    width:usize, height:usize, scale:u32, pixels:Vec<Color>, rects:Vec<[i64;4]>,
    points:Vec<(usize,usize)>, clips:Vec<Clip>, labels:Vec<(String,i32,i32,f32,Clip)>,
}
impl Surface {
    fn new(width:usize,height:usize,_:libgfx::surface::Format)->Result<Self,String> {
        Ok(Self { width,height,scale:1,pixels:vec![Color::WHITE;width*height],rects:vec![],points:vec![],clips:vec![],labels:vec![] })
    }
    fn ui_scale(&self)->u32 {self.scale}
    fn width(&self)->usize {self.width}
    fn height(&self)->usize {self.height}
    fn batch<R>(&mut self,f:impl FnOnce(&mut Self)->R)->R {f(self)}
    fn clear(&mut self,c:Color) {self.pixels.fill(c)}
    fn put_pixel(&mut self,x:usize,y:usize,c:Color) {self.points.push((x,y));if x<self.width && y<self.height {self.pixels[y*self.width+x]=c}}
    fn wait(&self)->Result<(),String> {Ok(())}
    fn push_clip(&mut self,r:Clip) {self.clips.push(r)}
    fn pop_clip(&mut self) {self.clips.pop();}
}
mod shapes {
    pub fn clear_rects(_:&mut super::Surface,_:&[super::Clip]) { unreachable!() }
    pub fn fill_rects(f:&mut super::Surface,rects:&[super::Clip],c:super::Color) {for r in rects {fill_rect(f,r.x,r.y,r.w,r.h,c)}}
    pub fn fill_rect(f:&mut super::Surface,x:i32,y:i32,w:i32,h:i32,c:super::Color) {
        f.rects.push([x as i64,y as i64,w as i64,h as i64]);
        for py in y.max(0)..(y+h).min(f.height as i32) {for px in x.max(0)..(x+w).min(f.width as i32) {f.pixels[py as usize*f.width+px as usize]=c}}
    }
}
struct CachedFont;
struct FontMetrics {ascender:f32}
impl CachedFont {fn metrics(&self,_:f32)->FontMetrics {FontMetrics{ascender:0.0}}}
mod ttf_font {
    pub fn draw_text(f:&mut super::Surface,_:&mut super::CachedFont,t:&str,x:i32,y:i32,size:f32,_:super::Color)->i32 {
        f.labels.push((t.into(),x,y,size,*f.clips.last().unwrap()));0
    }
}
mod bitmap_font {
    pub struct FontMetrics {pub char_width:usize,pub char_height:usize}
    pub fn metrics_at(r:super::RasterHeight)->FontMetrics {
        if matches!(r,super::RasterHeight::Size32) {FontMetrics{char_width:16,char_height:32}} else {FontMetrics{char_width:8,char_height:16}}
    }
    pub fn draw_text(f:&mut super::Surface,t:&[u8],x:usize,y:usize,c:super::Color) {draw_text_at(f,t,x,y,c,super::RasterHeight::Size16)}
    pub fn draw_text_at(f:&mut super::Surface,t:&[u8],x:usize,y:usize,_:super::Color,r:super::RasterHeight) {
        let size=if matches!(r,super::RasterHeight::Size32) {32.0} else {16.0};
        f.labels.push((String::from_utf8_lossy(t).into_owned(),x as i32,y as i32,size,*f.clips.last().unwrap()));
    }
}
struct MenuBar;
impl MenuBar { fn draw(&self,_:&mut Surface,_:&Theme) {} }
impl libbui::widget::Widget for MenuBar {
    type Event=();
    fn rect(&self)->Rect {Rect::new(0,0,800,22)}
    fn draw(&self,_:&mut libgfx_real::surface::Surface,_:&Theme) {}
    fn update(&mut self,_:&libbui::InputState) {}
    fn tree_nodes(&self,_:&str,_:Option<&str>,_:Rect,_:&Theme)->Vec<libbui::tree::Node> {vec![]}
}
struct Picker { rect:Rect }
impl Picker {
    fn draw(&self,f:&mut Surface,_:&Theme) {let s=f.scale as i32;let r=self.rect;shapes::fill_rect(f,r.x*s,r.y*s,r.w*s,r.h*s,Color::WHITE)}
    fn mode(&self)->libbui::widget::file_picker::Mode {libbui::widget::file_picker::Mode::Open}
    fn tree_nodes(&self,key:&str,parent:Option<&str>,_:Rect)->Vec<libbui::tree::Node> {
        let r=[self.rect.x as i64,self.rect.y as i64,self.rect.w as i64,self.rect.h as i64];
        vec![libbui::tree::Node{key:key.into(),parent:parent.map(Into::into),role:libbui::tree::Role::Dialog,name:"Open".into(),
            value:serde_json::Value::Null,bounds:r,clip:r,flags:vec![]}]
    }
}
use libbui::widget::dialog::Dialog;
// Gus Kit's dialogs are the toolkit's dialog, which draws into a real surface; here they
// publish their nodes, the rects the dialog lays out and draws, at the window's scale.
struct SessionDialog {dialog:Dialog}
fn session_form()->libbui::widget::form::Form {
    use libbui::widget::form::{Form,Row,Section};
    let mut form=Form::new(Rect::new(0,0,0,0));
    form.set_sections(vec![Section::new("").row(Row::field("session-address","Address",64)).row(Row::field("session-name","Your name",64).filled("Peer"))]);
    form
}
impl SessionDialog {
    fn nodes(&self,message:&str,window:Rect,scale:i32)->Vec<libbui::tree::Node> {
        node::dialog(self.dialog.tree_nodes("session-dialog",Some("root"),window),"session-dialog",&["session-address","session-name"],serde_json::json!({"status":message}),scale)
    }
}
mod unsaved { pub struct Question {pub dialog:libbui::widget::dialog::Dialog} impl Question {pub fn shown(&self)->bool {true}} }
// CANVAS_MODULE
use canvas::Canvas;
struct Model {name:String,state:String}
impl node::Collaboration for Model {fn collab_value(&self)->serde_json::Value {serde_json::Value::Null}}
struct Core {model:Model}
struct Session {core:Core}
// Nobody else is in these windows' sessions.
struct Cursors;
impl Cursors {
    fn draw(&self,_:&mut Surface,_:&Canvas,_:impl FnMut(&mut Surface,&str,i32,Clip,Color)) {}
    fn strokes(&self)->impl Iterator<Item=Stroke<'_>> {std::iter::empty()}
}
struct App {
    image:Drawing,texture:u8,living:living::Living,shown:u32,
    width:usize,height:usize,tool:usize,widths:[i32;11],styles:[Option<canvas::shape::Style>;11],aim:Point,hue:u16,sat:u8,val:u8,recent:[[u8;3];8],
    stroke:Option<Vec<(i32,i32)>>, selected_color:Option<[u8;3]>, palette:Option<(u16,Surface)>,
    controls:Option<(panel::Controls,Surface)>, panel:panel::Panel, window:(u32,u32),
    canvas_surface:Option<(Canvas,Surface)>,picker:Option<Picker>,confirm:Option<unsaved::Question>,asking:Option<(Dialog,std::path::PathBuf)>,
    session:Option<Session>,session_dialog:Option<SessionDialog>,message:String,
    file:Option<PathBuf>,cursors:Cursors,tree_stale:bool,
    // APP_LAYOUT_FIELD
}
type Point=canvas::Point;
impl App {
    fn canvas(&self)->&Drawing {&self.image}
    fn deselect(&mut self) {}
    fn dress(&mut self,_:panel::Choice)->bool {false}
    fn status(&self)->&str {&self.message}
    fn color(&self)->[u8;3] {self.selected_color.unwrap_or_else(||node::hsv_to_rgb(self.hue,self.sat,self.val))}
    fn undo_depth(&self)->usize {0}
    fn redo_depth(&self)->usize {0}
    fn dirty(&self)->bool {false}
    fn takes_strokes(&self)->bool {true}
    fn live(&self)->Option<&Session> {self.session.as_ref()}
    fn told_session(&self)->Option<&Session> {self.session.as_ref()}
    fn logical_window(&self)->Rect {Rect::new(0,0,self.window.0 as i32/self.layout.scale,self.window.1 as i32/self.layout.scale)}
    fn draw_modal(&self,_:&mut Surface,_:&Theme) {}
    fn draw_bars(&self,_:&mut Surface,_:&Theme) {}
    // The status line, the buttons, the popover's panel, and the tooltip do too.
    fn fit_name(&self,_:Option<&mut CachedFont>,_:f32,name:&str,_:&Theme)->String {name.into()}
    fn draw_status(&self,_:&mut Surface,_:i32,_:&Theme) {}
    fn draw_controls(&self,_:&mut Surface,_:&Theme) {}
    fn draw_popover(&self,_:&mut Surface,_:&Theme) {}
    fn draw_tooltip(&self,_:&mut Surface,_:&Theme) {}
    // APP_METHODS
}
struct Window {scale:u32,tree:Option<libbui::tree::Tree>}
impl Window {
    fn width(&self)->u32 {800*self.scale}
    fn height(&self)->u32 {600*self.scale}
    fn display_path(&self)->&str {"font.ttf"}
    fn tree_reader_count(&self)->u64 {0}
    fn set_tree(&mut self,t:libbui::tree::Tree) {self.tree=Some(t)}
}
mod node {
    // NODE_MODULE
}
// CONSTANTS
// LAYOUT_MODULE
// PANEL_MODULE
// PRODUCTION
fn sample(scale:u32,ttf:bool)->(App,Surface,libbui::tree::Tree) {
    let mut app=App {image:Drawing::new(200,120),texture:0,living:Default::default(),shown:0,width:200,height:120,tool:0,widths:[5;11],styles:Default::default(),aim:(0,0),hue:120,sat:0,val:0,recent:[[0;3];8],stroke:None,selected_color:None,
        palette:None,controls:None,panel:opened(scale),window:(800*scale,600*scale),canvas_surface:None,picker:None,asking:None,confirm:Some(unsaved::Question{dialog:Dialog::unsaved_changes(Some("drawing.png"),"drawing").open(Rect::new(0,0,800,600),Theme::active())}),session:None,
        session_dialog:Some(SessionDialog{dialog:Dialog::new("Join a Session","Enter the address of the computer hosting the drawing.").with_form(session_form()).button(0,"Cancel",libbui::widget::dialog::Kind::Cancel).button(1,"Join",libbui::widget::dialog::Kind::Default).open(Rect::new(0,0,800,600),Theme::active())}),
        message:"Ready".into(),file:None,cursors:Cursors,tree_stale:true,
        // APP_LAYOUT_INIT
    };
    let mut fb=Surface::new((800*scale) as usize,(600*scale) as usize,libgfx::surface::Format::BGRX).unwrap();fb.scale=scale;
    let mut font=ttf.then_some(CachedFont);
    render(&mut fb,&mut app,&MenuBar,&mut font,14.0).unwrap();
    let mut win=Window{scale,tree:None};publish(&mut win,&app,&MenuBar,14.0);
    // File picker is modal, but must share the same scaling contract.
    app.session_dialog=None;app.confirm=None;app.picker=Some(Picker{rect:Rect::new(150,100,500,400)});
    render(&mut fb,&mut app,&MenuBar,&mut font,14.0).unwrap();publish(&mut win,&app,&MenuBar,14.0);
    let picker=win.tree.take().unwrap().children.into_iter().find(|n|n.key=="open").unwrap();
    app.picker=None;app.confirm=Some(unsaved::Question{dialog:Dialog::unsaved_changes(Some("drawing.png"),"drawing").open(Rect::new(0,0,800,600),Theme::active())});
    app.session_dialog=Some(SessionDialog{dialog:Dialog::new("Join a Session","Enter the address of the computer hosting the drawing.").with_form(session_form()).button(0,"Cancel",libbui::widget::dialog::Kind::Cancel).button(1,"Join",libbui::widget::dialog::Kind::Default).open(Rect::new(0,0,800,600),Theme::active())});
    publish(&mut win,&app,&MenuBar,14.0);let mut tree=win.tree.unwrap();tree.children.push(picker);
    (app,fb,tree)
}
use libbui::InputState;
use panel::Choice;
/// The well's popover, open as a click opens it.
fn opened(scale:u32)->panel::Panel {
    let l=Layout::new(scale,800*scale,600*scale);
    let mut p=panel::Panel::new(&l);p.open(panel::Well::Color,&l,Theme::active());p
}
/// A press and its release at a device pixel, as the app's events bring them to its palette.
fn click(app:&mut App,x:i32,y:i32) {
    let s=app.layout.scale;
    for (down,before) in [(1,0),(0,1)] {app.pointer(&InputState::from_raw(x/s,y/s,down,before,0),x,y);}
}
#[test]
fn scaled_drawing_publication_and_tool_centres() {
    for ttf in [true,false] {
        let (_,one,t1)=sample(1,ttf);let (mut app,two,t2)=sample(2,ttf);
        assert_eq!(one.rects.len(),two.rects.len());
        for (a,b) in one.rects.iter().zip(&two.rects) {
            let expected=a.map(|v|v*2);
            assert_eq!(*b,expected,"drawn rectangle must follow UI scale");
        }
        for (a,b) in one.labels.iter().zip(&two.labels) {
            assert_eq!((&b.0,b.1,b.2,b.3,b.4),(&a.0,a.1*2,a.2*2,a.3*2.0,Clip::new(a.4.x*2,a.4.y*2,a.4.w*2,a.4.h*2)),"text and clip must scale");
        }
        for n in &t2.children {
            let original=t1.children.iter().find(|a|a.key==n.key).unwrap();
            let expected=original.bounds.map(|v|v*2);
            assert_eq!(n.bounds,expected,"{} semantic scale",n.key);
            // The dialogs, the buttons, and the popover's panel draw through the toolkit into a real surface this recorder stands in
            // for; their nodes still scale with the window, checked above.
            let toolkit=["session-","confirm","tool-","size-","style-","color-popover"].iter().any(|k|n.key.starts_with(k));
            if n.key!="hue" && n.key!="sv" && !toolkit {
                // The palette's controls are drawn into its retained surface, which the window
                // shows at the palette's origin.
                let (palette,c)=(&app.controls.as_ref().unwrap().1,app.layout.controls());
                let at=|r:[i64;4]|[r[0]+c.x as i64,r[1]+c.y as i64,r[2],r[3]];
                let drawn=|s:&Surface,place:&dyn Fn([i64;4])->[i64;4]| s.rects.iter().any(|r|place(*r)==n.bounds)
                    || s.labels.iter().any(|l|place([l.4.x as i64,l.4.y as i64,l.4.w as i64,l.4.h as i64])==n.bounds);
                assert!(drawn(&two,&|r|r) || drawn(palette,&at),"{} publication {:?} must equal drawn bounds",n.key,n.bounds);
            }
        }
        let palette=&app.palette.as_ref().unwrap().1;
        let bar=[0,0,palette.rects.iter().map(|r|r[0]+r[2]).max().unwrap(),palette.rects.iter().map(|r|r[1]+r[3]).max().unwrap()];
        let square=[palette.points.iter().map(|p|p.0).min().unwrap() as i64,
            palette.points.iter().map(|p|p.1).min().unwrap() as i64,
            (palette.points.iter().map(|p|p.0).max().unwrap()+1) as i64,
            (palette.points.iter().map(|p|p.1).max().unwrap()+1) as i64];
        let hue=t2.children.iter().find(|n|n.key=="hue").unwrap();
        let sv=t2.children.iter().find(|n|n.key=="sv").unwrap();
        let (px,py)=(app.layout.palette.x as i64,app.layout.palette.y as i64);
        assert_eq!(hue.bounds,[px+bar[0],py+bar[1],bar[2]-bar[0],bar[3]-bar[1]],"hue publishes drawn stripe extent");
        assert_eq!(sv.bounds,[px+square[0],py+square[1],square[2]-square[0],square[3]-square[1]],"SV publishes written pixel extent");
        // A click outside the open popover only closes it.
        app.tool=3;
        let r=app.layout.tools[0];click(&mut app,r.x+r.w/2,r.y+r.h/2);
        assert!(!app.panel.is_open() && app.tool==3);
        for (i,name) in NAMES.iter().enumerate() {
            let n=t2.children.iter().find(|n|n.key==format!("tool-{name}")).unwrap();
            app.tool=(i+1)%7;click(&mut app,(n.bounds[0]+n.bounds[2]/2) as i32,(n.bounds[1]+n.bounds[3]/2) as i32);
            assert_eq!(app.tool,i,"scaled tool centre selects {name}");
        }
        let l=app.layout;
        assert_eq!(app.point(l.canvas_x+35,l.canvas_y+39),Some((17,19)));
        assert_eq!(app.point(l.canvas_x+17,l.canvas_y-1),None);
        // The well opens the picker again over the image.
        click(&mut app,l.well.x+l.well.w/2,l.well.y+l.well.h/2);
        assert!(app.panel.is_open());
        let (hx,hy,sx,sy)=(l.hue.x+l.hue.w/3,l.hue.y+l.hue.h/2,l.sv.x+l.sv.w*4/5,l.sv.y+l.sv.h/5);
        click(&mut app,hx,hy);click(&mut app,sx,sy);
        let [r,g,b]=app.color();
        assert!(app.hue==120 && r==b && g>r && r>0,"scaled colour target picks a green from the square: {:?}",app.color());
        // The sample's last frame shows the file picker over the image; draw the open picker alone.
        app.picker=None;app.confirm=None;app.session_dialog=None;
        let mut shown=Surface::new(two.width,two.height,libgfx::surface::Format::BGRX).unwrap();shown.scale=2;
        render(&mut shown,&mut app,&MenuBar,&mut None,14.0).unwrap();
        let at=|x:i32,y:i32|shown.pixels[y as usize*shown.width+x as usize];
        assert_eq!(at(hx,hy),Color::rgb(0,255,0),"the knob on the bar shows its hue");
        assert_eq!(at(sx,sy),Color::rgb(r,g,b),"the knob in the square shows the colour a press there picks");
        // A swatch in the picker shows the colour a press on it picks.
        let swatch=l.presets[9];
        let (wx,wy)=(swatch.x+swatch.w/2,swatch.y+swatch.h/2);
        click(&mut app,wx,wy);
        assert!(app.panel.is_open(),"a swatch is chosen inside the picker");
        let [r,g,b]=app.color();
        assert_eq!(at(wx,wy),Color::rgb(r,g,b));
    }
}
