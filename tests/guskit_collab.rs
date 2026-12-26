#![allow(dead_code)]
extern crate alloc;
#[path = "../userspace/programs/src/guskit/dimensions.rs"] mod dimensions;
extern crate self as libbui;
#[path = "../libs/libbui/src/tree.rs"] pub mod tree;
#[path = "../userspace/programs/src/guskit/canvas.rs"] mod canvas;
#[path = "../userspace/programs/src/guskit/scene.rs"] mod scene;
#[path = "../userspace/programs/src/guskit/collab.rs"] mod collab;
#[path = "fixtures/guskit_ops.rs"] mod ops;
#[path = "../userspace/programs/src/guskit/node.rs"] mod node;
use canvas::{shape::{Shape, Style}, textures::{Paint, TEXTURES}, Canvas};
use collab::Core;
use libcollab::{coverage, queue::{SendError, Transport, QUEUE_LIMIT}, wire::{encode, Area, Change, DrawOp, Id, Message, Point, Sight, BEFORE, MAX_POINTS}};
use scene::Drawing;
use libjson::json;

fn pencil(x: i32, color: [u8; 3]) -> DrawOp { line(0, 1, Paint::plain(color), &[(x, 0), (x, 3)]).of(x as u32 + 1) }
/// What a tool draws, as one operation.
fn line(tool: usize, width: i32, paint: Paint, points: &[Point]) -> DrawOp {
    let [op] = <[DrawOp; 1]>::try_from(collab::stroke(tool, width, Style::Outline, paint, points)).unwrap();
    op.of(1)
}
fn letters(paint: Paint, area: Area, levels: impl Iterator<Item = u8>) -> DrawOp {
    DrawOp::Letters { gesture: 1, part: 0, paint: paint.into(), area, coverage: coverage::pack(&levels.collect::<Vec<_>>()).into() }
}
/// A picture that something was painted on before the drawing knew its things.
fn old(width: usize, height: usize, paint: impl FnOnce(&mut Canvas)) -> Drawing { let mut canvas = Canvas::new(width, height); paint(&mut canvas); Drawing::on_paper(&canvas) }
/// What a drawing looks like: a part of it from 0 on, and whether all of two is the same.
trait Looks { fn seen(&self, width: i32, height: i32) -> Canvas; fn same(&self, other: &Self) -> bool; fn digest(&self) -> ([u8; 32], Option<Area>); }
impl Looks for Drawing {
    fn seen(&self, width: i32, height: i32) -> Canvas { self.part(Area::new(0, 0, width, height)) }
    fn same(&self, other: &Self) -> bool { self.digest() == other.digest() }
    fn digest(&self) -> ([u8; 32], Option<Area>) { (self.part(self.used().unwrap_or_default().wider(1)).digest(), self.used()) }
}
/// Where the host of these tests looks.
const SIGHT: Sight = Sight { at: (-300, 40), zoom: 128 };
/// The drawing as a host sends it to somebody who joins.
fn sent(drawing: &Drawing) -> [Message; 3] {
    let data = drawing.to_bytes(None);
    [Message::Welcome { peer: 1, sight: SIGHT, bytes: data.len() as u32 }, Message::SyncChunk { offset: 0, data }, Message::SyncEnd]
}
fn join(host: &mut Core, conn: u32, name: &str) {
    host.connect(conn);
    host.receive(conn, &encode(&Message::Hello { version:libcollab::host::VERSION, name:name.as_bytes().to_vec() }).unwrap());
}
fn remote(host: &mut Core, conn: u32, local: u32, op: DrawOp) {
    host.receive(conn, &encode(&Message::Op { local, op }).unwrap());
}
#[test]
fn replay_draws_live_operations_with_the_canvas_renderer() {
    let mut direct = Canvas::new(20, 20);
    let mut host = Core::host("Host", Drawing::default());
    let ops = [line(0, 1, Paint::plain([1, 2, 3]), &[(0, 0), (0, 3)]), line(1, 5, Paint::plain([4, 5, 6]), &[(4, 4), (5, 5)]),
        line(6, 5, Paint::plain([0; 3]), &[(4, 4), (5, 5)]), line(2, 1, Paint::plain([7, 8, 9]), &[(0, 8), (12, 10)]), line(3, 1, Paint::plain([10, 11, 12]), &[(15, 15), (10, 12)]),
        line(4, 1, Paint::plain([13, 14, 15]), &[(10, 5), (13, 5)]), line(5, 1, Paint::plain([16, 17, 18]), &[(19, 19)])];
    direct.pencil(&[(0,0),(0,3)],[1,2,3]);
    direct.brush(&[(4,4),(5,5)],5,[4,5,6]);
    direct.erase(&[(4,4),(5,5)],5);
    direct.line((0,8),(12,10),[7,8,9]);
    direct.rectangle((15,15),(10,12),[10,11,12]);
    direct.circle((10,5),(13,5),[13,14,15]);
    for op in ops { host.submit(op); }
    // The paint runs out to the endless paper, and colors all of it.
    let direct:Vec<_>=direct.pixels().chunks(3).flat_map(|c|if c==[255;3] {[16,17,18]} else {[c[0],c[1],c[2]]}).collect();
    assert_eq!(host.model.canvas.seen(20,20).pixels(), direct);
    host.submit(DrawOp::Clear);
    assert!(host.model.canvas.is_empty());
}
#[test]
fn undo_removes_only_its_owners_target_and_node_reports_answers() {
    let mut host = Core::host("Host", Drawing::default());
    join(&mut host, 7, "Guest");
    host.submit(pencil(0,[1,2,3]));
    remote(&mut host,7,1,pencil(1,[4,5,6]));
    host.submit(pencil(2,[7,8,9]));
    host.submit(DrawOp::Undo);
    let mut expected=Canvas::new(4,4);
    expected.pencil(&[(0,0),(0,3)],[1,2,3]);
    expected.pencil(&[(1,0),(1,3)],[4,5,6]);
    assert_eq!(host.model.canvas.seen(4,4).pixels(),expected.pixels());
    let n=node::collab([0,0,4,4],&host.model);
    assert_eq!(n.key,"collab"); assert_eq!(n.role,tree::Role::Status);
    assert_eq!(n.value["role"],"host"); assert_eq!(n.value["name"],"Host");
    assert_eq!(n.value["peers"],json!([{"id":1,"name":"Guest"}]));
    assert_eq!(n.value["state"],"connected"); assert!(n.value["reason"].is_null());
    assert_eq!(n.value["submitted"],json!([{"id":1,"global":1},{"id":2,"global":3},{"id":3,"global":4}]));
    assert_eq!(n.value["applied"],json!([1,2,3,4]));
    host.submit(DrawOp::Undo); host.submit(DrawOp::Undo);
    assert_eq!(node::collab([0;4],&host.model).value["submitted"][4],json!({"id":5,"refused":"nothing-to-undo"}));
    host.closed(7,"disconnected");
    assert_eq!(host.model.status,"Guest left");
}
struct Slow(Vec<u8>, bool);
impl Transport for Slow {
    type Error=();
    fn send(&mut self,_:u32,bytes:&[u8])->Result<usize,SendError<()>> {
        if self.1 { return Err(SendError::WouldBlock); }
        let n=bytes.len().min(4096); self.0.extend_from_slice(&bytes[..n]); self.1=true; Ok(n)
    }
}
#[test]
fn lazy_sync_keeps_live_operations_ordered_and_publishes_peer_identity() {
    // Every pixel in a color of its own, as in a photo.
    let mut base=Drawing::on_paper(&Canvas::from_pixels(800,424,&(0..800*424*3).map(|i|(i*i/7) as u8).collect::<Vec<_>>()).unwrap());
    base.act_alone(&line(0,1,Paint::plain([18,29,40]),&[(2,2),(7,4)]));
    let mut host=Core::host("Host", base);
    host.submit(pencil(0,[1,2,3]));
    join(&mut host,7,"Guest");
    let mut peer=Core::join("Guest");
    let mut sink=Slow(Vec::new(),false);
    let mut before_the_last=Vec::new();
    for i in 0..400 {
        if i==2 { host.submit(pencil(1,[4,5,6])); }
        sink.1=false; host.flush(7,&mut sink);
        assert!(host.queues.queued(7)<=QUEUE_LIMIT);
        for part in sink.0.chunks(137) {
            before_the_last.push((peer.model.state,peer.model.complete,peer.share()));
            peer.receive(1,part);
        }
        sink.0.clear();
        if !host.pending(7) { break; }
    }
    assert!(!host.pending(7));
    // Nobody takes it for whole before the last stroke is there too.
    assert!(before_the_last.iter().all(|&(state,complete,share)|state!="connected" && !complete && share<Some(100)));
    assert!(peer.model.complete && peer.share()==Some(100));
    assert_eq!(peer.model.canvas.digest(),host.model.canvas.digest());
    let n=node::collab([0;4],&peer.model);
    assert_eq!(n.value["peers"],json!([{"id":0,"name":"Host"}]));
    assert_eq!(n.value["applied"],json!([1,2]));
    assert_eq!(n.value["state"],"connected");
    peer.submit(pencil(3,[7,8,9])); peer.closed(1,"disconnected");
    assert!(peer.model.complete);
    assert_eq!(peer.model.status,"The session has ended");
    assert_eq!(node::collab([0;4],&peer.model).value["submitted"],json!([{"id":1,"refused":"disconnected"}]));
}

#[test]
fn undo_removes_a_whole_freehand_gesture_and_preserves_other_peers() {
    for tool in [0, 1, 6] {
        let mut host = Core::host("Host", Drawing::default());
        join(&mut host,7,"Guest");
        remote(&mut host,7,1,pencil(70,[1,2,3]));
        let before=host.model.canvas.clone();
        let points: Vec<_>=(0..60).map(|x|(x,10)).collect();
        host.submit_stroke(collab::stroke(tool,5,Style::Outline,Paint::plain([4,5,6]),&points));
        assert_eq!(host.model.undo_depth(),1,"one gesture is one undo entry");
        host.submit(DrawOp::Undo);
        assert_eq!(host.model.canvas.digest(),before.digest(),"whole gesture undone");
        host.submit_stroke(collab::stroke(tool,5,Style::Outline,Paint::plain([7,8,9]),&points));
        host.submit(DrawOp::Undo);
        assert_eq!(host.model.canvas.digest(),before.digest(),"next gesture is independent");
    }
}

#[test]
fn a_long_log_draws_the_same_for_who_joins_late() {
    let mut host=Core::host("Host",Drawing::default());
    let mut expected=Canvas::new(800,424);
    for i in 0..4096 {
        let x=i%800;
        let color=[(i/800) as u8,2,3];
        host.submit(pencil(x,color));
        expected.pencil(&[(x,0),(x,3)],color);
    }
    assert_eq!(host.model.canvas.seen(800,424).pixels(),expected.pixels());
    let mut peer=Core::join("Guest");
    let [welcome,chunk,end]=sent(&Drawing::default());
    for message in [welcome,chunk] { peer.receive(1,&encode(&message).unwrap()); }
    for batch in host.model.peer.log().chunks(128) {
        let bytes:Vec<_>=batch.iter().flat_map(|m|encode(m).unwrap()).collect();
        peer.receive(1,&bytes);
        assert!(peer.model.canvas.is_empty(),"it is drawn once, when all of it is here");
    }
    peer.receive(1,&encode(&end).unwrap());
    assert_eq!(peer.model.canvas.seen(800,424).pixels(),expected.pixels());
}

#[test]
fn pending_peers_wait_at_the_sequencing_barrier_and_converge() {
    let mut host=Core::host("Host", Drawing::default());
    let mut a=Core::join("A"); let mut b=Core::join("B");
    join(&mut host,7,"A"); join(&mut host,8,"B");
    struct Buffer(Vec<u8>);
    impl Transport for Buffer {
        type Error=();
        fn send(&mut self,_:u32,bytes:&[u8])->Result<usize,SendError<()>> {
            self.0.extend_from_slice(bytes); Ok(bytes.len())
        }
    }
    for (conn,peer) in [(7,&mut a),(8,&mut b)] {
        let mut wire=Buffer(Vec::new()); host.flush(conn,&mut wire); peer.receive(1,&wire.0);
        // Drain the outgoing Hello before submitting the drawing.
        peer.flush(1,&mut Buffer(Vec::new()));
    }
    a.submit(pencil(1,[1,2,3])); b.submit(pencil(1,[4,5,6]));
    let mut wa=Buffer(Vec::new()); a.flush(1,&mut wa);
    let mut wb=Buffer(Vec::new()); b.flush(1,&mut wb);
    for peer in [&a,&b] {
        assert!(peer.model.canvas.is_empty());
        assert!(peer.model.peer.response(1).is_none());
    }
    // Release both pending submissions in the reverse of their local order.
    host.receive(8,&wb.0); host.receive(7,&wa.0);
    for (conn,peer) in [(7,&mut a),(8,&mut b)] {
        let mut wire=Buffer(Vec::new()); host.flush(conn,&mut wire); peer.receive(1,&wire.0);
        assert_eq!(peer.model.canvas.digest(),host.model.canvas.digest());
        assert_eq!(peer.model.peer.log(),host.model.peer.log());
    }
    assert_eq!(a.model.peer.response(1),Some(&libcollab::peer::Response::Ack {global:2}));
    assert_eq!(b.model.peer.response(1),Some(&libcollab::peer::Response::Ack {global:1}));
}

#[path = "../userspace/programs/src/collab_lan_script.rs"] mod lan_script;
#[test]
fn lan_script_converges_through_two_cores() {
    struct Buffer(Vec<u8>);
    impl Transport for Buffer {
        type Error = ();
        fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, SendError<()>> {
            self.0.extend_from_slice(bytes); Ok(bytes.len())
        }
    }
    let mut host = Core::host("host", Drawing::default());
    let mut peer = Core::join("join");
    let original = host.model.canvas.clone();
    let original_digest = original.digest();
    host.connect(7);
    let mut hello = Buffer(Vec::new()); peer.flush(1, &mut hello); host.receive(7, &hello.0);
    while host.pending(7) {
        let mut wire = Buffer(Vec::new()); host.flush(7, &mut wire); peer.receive(1, &wire.0);
    }
    for ops in lan_script::strokes() { host.submit_stroke(ops); }
    for ops in lan_script::strokes() { peer.submit_stroke(ops); }
    let mut wire = Buffer(Vec::new()); peer.flush(1, &mut wire); host.receive(7, &wire.0);
    while host.pending(7) {
        let mut wire = Buffer(Vec::new()); host.flush(7, &mut wire); peer.receive(1, &wire.0);
    }
    assert_eq!(host.model.peer.log().len(), 8);
    assert_eq!(peer.model.peer.log().len(), 8);
    assert_eq!(host.model.canvas.digest(), peer.model.canvas.digest());
    let drawn = peer.model.canvas.clone();
    let drawn_digest = drawn.digest();
    host.submit(DrawOp::Undo);
    while host.pending(7) {
        let mut wire = Buffer(Vec::new()); host.flush(7, &mut wire); peer.receive(1, &wire.0);
    }
    assert_eq!(original.digest(), original_digest);
    assert_eq!(drawn.digest(), drawn_digest);
    assert_eq!(host.model.canvas.digest(), peer.model.canvas.digest());
    for core in [&host, &peer] {
        for id in &core.model.submitted {
            assert!(matches!(core.model.peer.response(*id), Some(libcollab::peer::Response::Ack { .. })));
        }
    }
}

/// Carry what `from` has to say to `to`, whose connection `from` is.
fn carry(from: &mut Core, conn: u32, to: &mut Core, back: u32) {
    struct Wire<'a>(&'a mut Core, u32);
    impl Transport for Wire<'_> {
        type Error = ();
        fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, SendError<()>> { self.0.receive(self.1, bytes); Ok(bytes.len()) }
    }
    while from.pending(conn) { from.flush(conn, &mut Wire(to, back)); }
}
#[test]
fn whoever_joins_hears_where_the_host_looks_at_that_moment() {
    let mut host = Core::host("Father", Drawing::default());
    host.look(Sight { at: (5, 5), zoom: 256 });
    host.look(SIGHT);
    let mut child = Core::join("Child");
    host.connect(7);
    for _ in 0..2 { carry(&mut child, 1, &mut host, 7); carry(&mut host, 7, &mut child, 1); }
    assert_eq!((child.model.state, child.model.sight), ("connected", SIGHT));
}
#[test]
fn every_texture_width_and_shape_is_the_same_picture_on_both_sides_and_for_who_joins_later() {
    assert_eq!(usize::from(libcollab::wire::TEXTURES), TEXTURES.len());
    let before = old(200, 120, |c| c.shape(&Shape::new(3, Style::Filled, 1, &[(150, 5), (190, 60)]), Paint { texture: 10, color: [40, 200, 60] }));
    let mut host = Core::host("Father", before);
    let mut child = Core::join("Child");
    let sync = |host: &mut Core, child: &mut Core, conn| for _ in 0..4 { carry(child, 1, host, conn); carry(host, conn, child, 1); };
    host.connect(7);
    sync(&mut host, &mut child, 7);
    for (i, texture) in (0..TEXTURES.len() as u8).enumerate() {
        let paint = Paint { texture, color: [20 * i as u8, 200, 255 - 9 * i as u8] };
        let (width, style) = ([1, 5, 22, 60][i % 4], Style::ALL[i % 3]);
        // Each tool has its place on the canvas.
        for (row, (tool, name)) in ["pencil", "brush", "line", "rectangle", "circle", "fill", "eraser", "text", "pull", "polygon"].into_iter().enumerate().filter(|(tool, _)| !(6..9).contains(tool)).enumerate() {
            let points = [(10 + 13 * i as i32, 10 + 15 * row as i32), (30 + 12 * i as i32, 20 + 14 * row as i32), (25 + 11 * i as i32, 30 + 13 * row as i32)];
            let ops = collab::stroke(tool, width, style, paint, &points);
            assert_eq!(ops.len(), 1, "{name}");
            let mut mine = host.model.canvas.seen(200, 120);
            match tool {
                0 | 1 => mine.stroke(&points, width, paint),
                // On crayon it takes the thing there, which the pixels alone do not say.
                5 => { let mut drawing = host.model.canvas.clone(); drawing.act_alone(&ops[0]); mine = drawing.seen(200, 120); }
                9 => mine.shape(&Shape::new(tool, style, width, &points), paint),
                _ => mine.shape(&Shape::new(tool, style, width, &[points[0], points[2]]), paint),
            }
            let who = if row % 2 == 0 { &mut host } else { &mut child };
            who.submit_stroke(ops);
            sync(&mut host, &mut child, 7);
            assert!(host.model.canvas.seen(200, 120).same(&mine), "{texture} with {name} changes at its release");
            assert_eq!(host.model.canvas.digest(), child.model.canvas.digest(), "{texture} with {name}");
        }
    }
    host.submit(DrawOp::Undo);
    child.submit(DrawOp::Undo);
    let mut late = Core::join("Mother");
    host.connect(8);
    for _ in 0..4 { sync(&mut host, &mut child, 7); sync(&mut host, &mut late, 8); }
    assert!(late.model.canvas.seen(200, 120).materials().is_some());
    assert!(late.model.canvas.same(&host.model.canvas) && child.model.canvas.same(&host.model.canvas));
}
#[test]
fn a_text_is_the_same_picture_on_both_sides_and_one_undo_takes_all_of_it() {
    let before = old(200, 120, |c| c.shape(&Shape::new(3, Style::Filled, 1, &[(20, 5), (90, 60)]), Paint { texture: 10, color: [40, 200, 60] }));
    let blank = before.digest();
    let mut host = Core::host("Father", before);
    let mut child = Core::join("Child");
    let sync = |host: &mut Core, child: &mut Core| for _ in 0..4 { carry(child, 1, host, 7); carry(host, 7, child, 1); };
    host.connect(7);
    sync(&mut host, &mut child);
    for texture in 0..TEXTURES.len() as u8 {
        // Two parts of one text, partly over what moves, with soft edges.
        let part = |n, y| match letters(Paint { texture, color: [250, 90, 30] }, Area::new(10, y, 150, 40), (0..150 * 40).map(|i| (i / 7 % 16) as u8)) {
            DrawOp::Letters { gesture, paint, area, coverage, .. } => DrawOp::Letters { gesture, part: n, paint, area, coverage },
            _ => unreachable!(),
        };
        child.submit_stroke(vec![part(0, 12), part(1, 52)]);
        sync(&mut host, &mut child);
        assert_ne!(child.model.canvas.digest(), blank);
        // It is one thing, also where its first part is.
        assert!(child.model.canvas.shows((12, 14), 0).is_some() && child.model.canvas.shows((12, 14), 0) == child.model.canvas.shows((12, 90), 0));
        assert_eq!(host.model.canvas.digest(), child.model.canvas.digest(), "{texture}");
        child.submit(DrawOp::Undo);
        sync(&mut host, &mut child);
        assert_eq!((host.model.canvas.digest(), child.model.canvas.digest()), (blank, blank), "{texture}");
    }
    // One whose letters are not as many as its pixels ends its writer's connection, and changes nothing.
    child.submit(DrawOp::Letters { gesture: 1, part: 0, paint: Paint::plain([0; 3]).into(), area: Area::new(0, 0, 9, 9), coverage: [0xff, 9].into() });
    sync(&mut host, &mut child);
    assert!(host.model.peers.is_empty() && host.model.canvas.digest() == blank);
}
#[test]
fn letters_that_an_undo_took_back_leave_every_log_and_a_later_join_is_the_same() {
    let mut host = Core::host("Father", Drawing::default());
    let (mut child, mut late) = (Core::join("Child"), Core::join("Mother"));
    let sync = |host: &mut Core, child: &mut Core, conn| for _ in 0..4 { carry(child, 1, host, conn); carry(host, conn, child, 1); };
    host.connect(7);
    sync(&mut host, &mut child, 7);
    let text = |n: u8| letters(Paint::plain([n, 90, 30]), Area::new(10, 5, 150, 100), (0..150 * 100).map(|i| (i % 16) as u8));
    for n in 0..20 {
        for core in [&mut host, &mut child] {
            core.submit_stroke(vec![text(n), text(n + 1)]);
            if n > 0 { core.submit(DrawOp::Undo); }
        }
        sync(&mut host, &mut child, 7);
    }
    let kept = |core: &Core| core.model.peer.log().iter().map(|m| match m { Message::Apply { op: DrawOp::Letters { coverage, .. }, .. } => coverage.len(), _ => 0 }).sum::<usize>();
    // The two texts of two parts that show, and next to nothing of the 38 others.
    for core in [&host, &child] { assert!((60_000..61_000).contains(&kept(core)), "{} bytes", kept(core)); }
    host.connect(8);
    for _ in 0..4 { sync(&mut host, &mut late, 8); }
    assert_eq!((late.model.canvas.digest(), late.model.peer.log()), (host.model.canvas.digest(), host.model.peer.log()));
    assert_eq!(child.model.canvas.digest(), host.model.canvas.digest());
    // The log a later join gets is as short.
    assert_eq!(kept(&late), kept(&host));
}
#[test]
fn the_whole_drawing_has_what_is_on_its_way_until_the_log_has_it() {
    let mut peer = Core::join("Child");
    let blank = Drawing::default();
    let hear = |peer: &mut Core, message: Message| peer.receive(1, &encode(&message).unwrap());
    for message in sent(&blank) { hear(&mut peer, message); }
    let (mut mine, mut both) = (Canvas::new(8, 8), Canvas::new(8, 8));
    mine.pencil(&[(2, 0), (2, 3)], [1, 2, 3]);
    both.pencil(&[(4, 0), (4, 3)], [4, 5, 6]);
    let theirs = both.clone();
    both.pencil(&[(2, 0), (2, 3)], [1, 2, 3]);
    peer.submit(pencil(2, [1, 2, 3]));
    assert!(peer.model.canvas.is_empty() && peer.model.whole().seen(8, 8).same(&mine));
    // Somebody else's comes first, and the answer comes before the operation.
    hear(&mut peer, Message::Apply { global: 1, peer: 0, local: 1, op: pencil(4, [4, 5, 6]) });
    assert!(peer.model.canvas.seen(8, 8).same(&theirs) && peer.model.whole().seen(8, 8).same(&both));
    hear(&mut peer, Message::Ack { local: 1, global: 2 });
    assert!(peer.model.canvas.seen(8, 8).same(&theirs) && peer.model.whole().seen(8, 8).same(&both));
    hear(&mut peer, Message::Apply { global: 2, peer: 1, local: 1, op: pencil(2, [1, 2, 3]) });
    assert!(peer.model.canvas.seen(8, 8).same(&both) && peer.model.whole().seen(8, 8).same(&both));
    // An undo on its way counts too, also when the session ends before it arrives.
    peer.submit(DrawOp::Undo);
    assert!(peer.model.canvas.seen(8, 8).same(&both) && peer.model.whole().seen(8, 8).same(&theirs));
    peer.closed(1, "disconnected");
    assert!(peer.model.canvas.seen(8, 8).same(&theirs) && peer.model.whole().seen(8, 8).same(&theirs));
}
#[test]
fn a_second_welcome_ends_the_session_and_leaves_the_drawing_as_it_was() {
    let canvas = old(8, 8, |c| c.shape(&Shape::new(3, Style::Filled, 1, &[(1, 1), (5, 5)]), Paint { texture: 9, color: [0; 3] }));
    let mut peer = Core::join("Child");
    for message in sent(&canvas) { peer.receive(1, &encode(&message).unwrap()); }
    assert_eq!(peer.model.state, "connected");
    peer.receive(1, &encode(&Message::Welcome { peer: 1, sight: Sight::default(), bytes: 3 }).unwrap());
    assert_eq!((peer.model.state, peer.model.sight), ("disconnected", SIGHT));
    assert!(peer.model.canvas.same(&canvas));
}
#[test]
fn a_first_copy_that_is_none_ends_the_join() {
    let canvas = old(8, 8, |c| c.shape(&Shape::new(3, Style::Filled, 1, &[(1, 1), (5, 5)]), Paint { texture: 9, color: [0; 3] }));
    let [_, chunk, end] = sent(&canvas);
    let Message::SyncChunk { data: good, .. } = chunk else { unreachable!() };
    let mut more = good.clone();
    more.push(0);
    for (bytes, joins) in [(good.clone(), true), (more, false), (good[..good.len() - 1].to_vec(), false), (good[..5].to_vec(), false), (Vec::new(), false)] {
        let mut peer = Core::join("Child");
        for message in [Message::Welcome { peer: 1, sight: SIGHT, bytes: bytes.len() as u32 }, Message::SyncChunk { offset: 0, data: bytes }, end.clone()] { peer.receive(1, &encode(&message).unwrap()); }
        assert_eq!(peer.model.state == "connected", joins, "{}", peer.model.state);
        assert!(!joins || peer.model.canvas.same(&canvas));
    }
    // A host that sends more than it said.
    let mut peer = Core::join("Child");
    for message in [Message::Welcome { peer: 1, sight: SIGHT, bytes: 4 }, Message::SyncChunk { offset: 0, data: good }] { peer.receive(1, &encode(&message).unwrap()); }
    assert_eq!(peer.model.state, "disconnected");
}

/// Everybody's hands at once: each draws, erases, pours, moves, resizes, recolors, removes, and takes back, on things
/// that another one may have in hand or have removed, and what they send meets on its way. Whoever joins in the middle,
/// all of them have the same pixels and the same things when it is quiet.
#[test]
fn whatever_two_sides_do_at_once_they_and_who_joins_later_have_the_same_drawing() {
    let size = (120, 90);
    for seed in 0..60 {
        // Some of them draw on both sides of 0, and some far away.
        let corner = [(0, 0), (-60, -45), (-1_000_000, 70_000)][seed as usize % 3];
        let mut dice = ops::Dice(seed * 31 + 7, seed % 2 == 0, corner);
        let mut start = Drawing::default();
        for _ in 0..6 { let op = ops::some_op(&mut dice, size, &start); start.act_alone(&op); }
        let mut sides = vec![Core::host("Father", start), Core::join("Child")];
        sides[0].connect(7);
        let sync = |sides: &mut Vec<Core>| for _ in 0..4 { for n in 1..sides.len() {
            let (host, rest) = sides.split_at_mut(1);
            carry(&mut rest[n - 1], 1, &mut host[0], 6 + n as u32);
            carry(&mut host[0], 6 + n as u32, &mut rest[n - 1], 1);
        } };
        sync(&mut sides);
        for step in 0..60 {
            if step == 30 { sides.push(Core::join("Mother")); sides[0].connect(8); }
            let n = dice.next(sides.len() as u32) as usize;
            if sides[n].model.state == "connected" {
                match dice.next(12) {
                    0 | 1 => { sides[n].submit(DrawOp::Undo); }
                    2 if dice.next(8) == 0 => { sides[n].submit(DrawOp::Clear); }
                    _ => { let op = ops::some_op(&mut dice, size, sides[n].model.whole()); sides[n].submit_stroke(vec![op]); }
                }
            }
            // What one of them sends waits, and so does what comes back.
            if sides.len() > 2 || dice.next(3) == 0 {
                let n = 1 + dice.next(sides.len() as u32 - 1) as usize;
                let (host, rest) = sides.split_at_mut(1);
                if dice.next(2) == 0 { carry(&mut rest[n - 1], 1, &mut host[0], 6 + n as u32); } else { carry(&mut host[0], 6 + n as u32, &mut rest[n - 1], 1); }
            }
        }
        sync(&mut sides);
        let all = |core: &Core| core.model.canvas.to_bytes(None);
        for side in &sides[1..] {
            assert_eq!(side.model.state, "connected", "seed {seed}: {:?}", side.model.reason);
            assert!(side.model.canvas.same(&sides[0].model.canvas), "seed {seed}");
            assert!(all(side) == all(&sides[0]) && side.model.canvas.state() == sides[0].model.canvas.state(), "seed {seed}: other things");
            assert!(side.model.whole().same(&side.model.canvas), "seed {seed}: nothing waits");
        }
    }
}

/// Two hands on one shape: the one that lets go last in the host's order has it. There is one of it, where that hand
/// put it, and each of the two takes back only what it did itself.
#[test]
fn of_two_hands_on_one_shape_the_last_has_it_and_a_removed_one_stays_removed() {
    let blue = Paint::plain([20, 60, 220]);
    let mut start = Drawing::default();
    start.act_alone(&DrawOp::Shape { gesture: 1, tool: 3, look: collab::look(1, Style::Filled, blue), points: [(10, 10), (29, 29)].into() });
    let mut host = Core::host("Father", start);
    let mut child = Core::join("Child");
    let sync = |host: &mut Core, child: &mut Core| for _ in 0..4 { carry(child, 1, host, 7); carry(host, 7, child, 1); };
    host.connect(7);
    sync(&mut host, &mut child);
    let thing = Id { peer: BEFORE, local: 1 };
    let to = |x| DrawOp::Change { thing, change: Change::Place { to: Area::new(x, 10, 20, 20), shift: (x - 10, 0) } };
    let blues = |core: &Core| { let c = core.model.canvas.seen(200, 120); (0..200 * 120).filter(|i| c.color(i % 200, i / 200) == blue.color).map(|i| i % 200).collect::<Vec<_>>() };
    let at = |core: &Core, x: usize| { let blues = blues(core); assert_eq!((blues.len(), blues.iter().min(), blues.iter().max()), (400, Some(&x), Some(&(x + 19)))); };
    // Both let go before either hears of the other: the host's comes first, so the child's stays.
    host.submit_stroke(vec![to(100)]);
    child.submit_stroke(vec![to(50)]);
    sync(&mut host, &mut child);
    at(&host, 50); at(&child, 50);
    child.submit(DrawOp::Undo);
    sync(&mut host, &mut child);
    at(&host, 100); at(&child, 100);
    // One removes it while the other pulls it.
    host.submit_stroke(vec![DrawOp::Change { thing, change: Change::Remove }]);
    child.submit_stroke(vec![to(70)]);
    sync(&mut host, &mut child);
    assert!(blues(&host).is_empty() && blues(&child).is_empty());
    host.submit(DrawOp::Undo);
    sync(&mut host, &mut child);
    at(&host, 70); at(&child, 70);
}

/// A template's lines are wider on a large canvas than anybody chooses, and a session on such a drawing goes on: Undo
/// begins from the drawing that it began with, and somebody can join.
#[test]
fn a_session_on_a_drawing_with_a_very_wide_line_takes_an_undo_and_a_guest() {
    let mut start = Drawing::default();
    start.act_alone(&DrawOp::Shape { gesture: 1, tool: 9, look: collab::look(110, Style::Both, Paint::plain([200, 40, 40])), points: [(500, 60), (640, 500), (360, 500)].into() });
    let mut host = Core::host("Father", start.clone());
    let mut child = Core::join("Child");
    host.connect(7);
    for _ in 0..4 { carry(&mut child, 1, &mut host, 7); carry(&mut host, 7, &mut child, 1); }
    assert_eq!(child.model.state, "connected", "{:?}", child.model.reason);
    assert!(child.model.canvas.same(&start) && child.model.canvas.to_bytes(None) == host.model.canvas.to_bytes(None));
    host.submit(pencil(4, [1, 2, 3]));
    host.submit(DrawOp::Undo);
    for _ in 0..4 { carry(&mut child, 1, &mut host, 7); carry(&mut host, 7, &mut child, 1); }
    assert!(host.model.canvas.same(&start) && child.model.canvas.same(&start));
}
/// The host removes a stroke while the rest of it is on its way: none of it comes back, on any side, until an Undo
/// takes that back, and then all of it does.
#[test]
fn a_stroke_that_is_removed_before_its_rest_came_stays_removed() {
    let mut host = Core::host("Father", Drawing::default());
    join(&mut host, 1, "Child");
    let points: Vec<Point> = (0..3 * MAX_POINTS as i32).map(|i| (10 + i % 700, 10 + i / 700 * 8)).collect();
    let ops = collab::stroke(1, 5, Style::Outline, Paint::plain([9, 200, 9]), &points);
    assert_eq!(ops.len(), 3);
    let mut rest = ops.into_iter().map(|op| op.of(1)).enumerate().map(|(i, op)| (i as u32 + 1, op));
    let (local, op) = rest.next().unwrap();
    remote(&mut host, 1, local, op);
    let id = host.model.canvas.shows(points[0], 0).unwrap();
    host.submit(DrawOp::Change { thing: id, change: Change::Remove });
    for (local, op) in rest { remote(&mut host, 1, local, op); }
    assert!(host.model.canvas.is_empty());
    let mut late = Core::join("Mother");
    host.connect(2);
    let sync = |host: &mut Core, late: &mut Core| for _ in 0..4 { carry(late, 1, host, 2); carry(host, 2, late, 1); };
    sync(&mut host, &mut late);
    assert!(late.model.state == "connected" && late.model.canvas.is_empty());
    host.submit(DrawOp::Undo);
    sync(&mut host, &mut late);
    for core in [&host, &late] { assert!(core.model.canvas.shows(points[0], 0) == Some(id) && core.model.canvas.shows(*points.last().unwrap(), 0) == Some(id)); }
}
/// A stroke with more points than a message carries is one thing that moves whole and that one Undo takes back.
#[test]
fn a_long_stroke_is_one_thing_on_both_sides() {
    let points: Vec<Point> = (0..3 * MAX_POINTS as i32 + 5).map(|i| (10 + i % 700, 10 + i / 700 * 8)).collect();
    let mut host = Core::host("Father", Drawing::default());
    let mut child = Core::join("Child");
    let sync = |host: &mut Core, child: &mut Core| for _ in 0..4 { carry(child, 1, host, 7); carry(host, 7, child, 1); };
    host.connect(7);
    sync(&mut host, &mut child);
    child.submit_stroke(collab::stroke(1, 3, Style::Outline, Paint { texture: 10, color: [9, 200, 9] }, &points));
    host.submit(pencil(1, [1, 2, 3]));
    sync(&mut host, &mut child);
    let id = host.model.canvas.shows(points[0], 0).unwrap();
    assert_eq!(host.model.canvas.shows(*points.last().unwrap(), 0), Some(id));
    let at = host.model.canvas.thing(id).unwrap().place();
    host.submit_stroke(vec![DrawOp::Change { thing: id, change: Change::Place { to: at.moved((0, 60)), shift: (0, 60) } }]);
    sync(&mut host, &mut child);
    assert_eq!(child.model.canvas.shows((10, 10), 0), None);
    assert!(child.model.canvas.shows((10, 70), 0) == Some(id) && child.model.canvas.same(&host.model.canvas));
    child.submit(DrawOp::Undo);
    sync(&mut host, &mut child);
    assert!(child.model.canvas.shows((10, 70), 0).is_none() && child.model.canvas.same(&host.model.canvas));
}
