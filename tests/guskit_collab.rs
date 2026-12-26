#![allow(dead_code)]
extern crate alloc;
#[path = "../userspace/programs/src/guskit/dimensions.rs"] mod dimensions;
extern crate self as libbui;
#[path = "../libs/libbui/src/tree.rs"] pub mod tree;
#[path = "../userspace/programs/src/guskit/canvas.rs"] mod canvas;
#[path = "../userspace/programs/src/guskit/collab.rs"] mod collab;
#[path = "../userspace/programs/src/guskit/node.rs"] mod node;
use canvas::{shape::{Shape, Style}, textures::{Paint, TEXTURES}, Canvas};
use collab::Core;
use libcollab::{queue::{SendError, Transport, QUEUE_LIMIT}, wire::{encode, DrawOp, Message}};
use serde_json::json;

fn pencil(x: i16, color: [u8; 3]) -> DrawOp {
    DrawOp::Pencil { x0:x, y0:0, x1:x, y1:3, color }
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
    let base = Canvas::new(20, 20);
    let mut direct = base.clone();
    let mut host = Core::host("Host", base, 20, 20);
    let ops = [pencil(0,[1,2,3]),
        DrawOp::Brush { x0:4,y0:4,x1:5,y1:5,width:5,color:[4,5,6] },
        DrawOp::Eraser { x0:4,y0:4,x1:5,y1:5,width:5 },
        DrawOp::Line { x0:0,y0:8,x1:12,y1:10,color:[7,8,9] },
        DrawOp::Rectangle { x:15,y:15,width:-5,height:-3,color:[10,11,12] },
        DrawOp::Circle { x:10,y:5,radius:3,color:[13,14,15] },
        DrawOp::Fill { x:19,y:19,color:[16,17,18] }];
    direct.pencil(&[(0,0),(0,3)],[1,2,3]);
    direct.brush(&[(4,4),(5,5)],5,[4,5,6]);
    direct.erase(&[(4,4),(5,5)],5);
    direct.line((0,8),(12,10),[7,8,9]);
    direct.rectangle((15,15),(10,12),[10,11,12]);
    direct.circle((10,5),(13,5),[13,14,15]);
    direct.fill((19,19),[16,17,18]);
    for op in ops { host.submit(op); }
    assert_eq!(host.model.canvas.pixels(), direct.pixels());
    host.submit(DrawOp::Clear);
    assert_eq!(host.model.canvas.pixels(), Canvas::new(20,20).pixels());
}
#[test]
fn undo_removes_only_its_owners_target_and_node_reports_answers() {
    let mut host = Core::host("Host", Canvas::new(4,4), 4,4);
    join(&mut host, 7, "Guest");
    host.submit(pencil(0,[1,2,3]));
    remote(&mut host,7,1,pencil(1,[4,5,6]));
    host.submit(pencil(2,[7,8,9]));
    host.submit(DrawOp::Undo);
    let mut expected=Canvas::new(4,4);
    expected.pencil(&[(0,0),(0,3)],[1,2,3]);
    expected.pencil(&[(1,0),(1,3)],[4,5,6]);
    assert_eq!(host.model.canvas.pixels(),expected.pixels());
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
    let mut base=Canvas::new(800,424);
    base.pencil(&[(2,2),(7,4)],[18,29,40]);
    let mut host=Core::host("Host",base,800,424);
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
    assert_eq!(peer.model.canvas.pixels(),host.model.canvas.pixels());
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
        let mut host = Core::host("Host", Canvas::new(80,20),80,20);
        join(&mut host,7,"Guest");
        remote(&mut host,7,1,pencil(70,[1,2,3]));
        let before=host.model.canvas.clone();
        let points: Vec<_>=(0..60).map(|x|(x,10)).collect();
        host.submit_stroke(collab::stroke(tool,5,Style::Outline,Paint::plain([4,5,6]),&points));
        assert_eq!(host.model.undo_depth(),1,"one gesture is one undo entry");
        host.submit(DrawOp::Undo);
        assert_eq!(host.model.canvas.pixels(),before.pixels(),"whole gesture undone");
        host.submit_stroke(collab::stroke(tool,5,Style::Outline,Paint::plain([7,8,9]),&points));
        host.submit(DrawOp::Undo);
        assert_eq!(host.model.canvas.pixels(),before.pixels(),"next gesture is independent");
    }
}

#[test]
fn long_log_applies_in_place_during_live_drawing_and_late_join() {
    let mut host=Core::host("Host",Canvas::new(800,424),800,424);
    let storage=host.model.canvas.pixels().as_ptr();
    let mut expected=Canvas::new(800,424);
    for i in 0..4096 {
        let x=(i%800) as i16;
        let color=[(i/800) as u8,2,3];
        host.submit(pencil(x,color));
        expected.pencil(&[(x as i32,0),(x as i32,3)],color);
        assert_eq!(host.model.canvas.pixels().as_ptr(),storage,"ordinary Apply must retain canvas storage");
    }
    let mut peer=Core::join("Guest");
    peer.receive(1,&encode(&Message::Welcome {peer:1,width:800,height:424}).unwrap());
    let base=Canvas::new(800,424);
    for (i,part) in base.pixels().chunks(65531).enumerate() {
        peer.receive(1,&encode(&Message::SyncChunk {offset:(i*65531) as u32,data:part.to_vec()}).unwrap());
    }
    peer.receive(1,&encode(&Message::SyncEnd).unwrap());
    let storage=peer.model.canvas.pixels().as_ptr();
    for batch in host.model.peer.log().chunks(128) {
        let bytes:Vec<_>=batch.iter().flat_map(|m|encode(m).unwrap()).collect();
        peer.receive(1,&bytes);
        assert_eq!(peer.model.canvas.pixels().as_ptr(),storage,"late join log applies in place");
    }
    assert_eq!(peer.model.canvas.pixels(),expected.pixels());
}

#[test]
fn pending_peers_wait_at_the_sequencing_barrier_and_converge() {
    let mut host=Core::host("Host",Canvas::new(4,4),4,4);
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
        assert_eq!(peer.model.canvas.pixels(),Canvas::new(4,4).pixels());
        assert!(peer.model.peer.response(1).is_none());
    }
    // Release both pending submissions in the reverse of their local order.
    host.receive(8,&wb.0); host.receive(7,&wa.0);
    for (conn,peer) in [(7,&mut a),(8,&mut b)] {
        let mut wire=Buffer(Vec::new()); host.flush(conn,&mut wire); peer.receive(1,&wire.0);
        assert_eq!(peer.model.canvas.pixels(),host.model.canvas.pixels());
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
    let mut host = Core::host("host", Canvas::new(64, 64), 64, 64);
    let mut peer = Core::join("join");
    let original = host.model.canvas.clone();
    let original_digest = original.digest();
    peer.model.canvas.digest();
    host.connect(7);
    let mut hello = Buffer(Vec::new()); peer.flush(1, &mut hello); host.receive(7, &hello.0);
    while host.pending(7) {
        let mut wire = Buffer(Vec::new()); host.flush(7, &mut wire); peer.receive(1, &wire.0);
    }
    for ops in lan_script::strokes() {
        host.model.canvas.digest();
        host.submit_stroke(ops);
        assert_eq!(host.model.canvas.digest(), libpixcheck::sha256(host.model.canvas.pixels()));
    }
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
    assert_eq!(host.model.canvas.digest(), libpixcheck::sha256(host.model.canvas.pixels()));
    assert_eq!(peer.model.canvas.digest(), libpixcheck::sha256(peer.model.canvas.pixels()));
    assert_eq!(host.model.canvas.digest(), peer.model.canvas.digest());
    for core in [&host, &peer] {
        for id in &core.model.submitted {
            assert!(matches!(core.model.peer.response(*id), Some(libcollab::peer::Response::Ack { .. })));
        }
    }
}

#[test]
fn join_adopts_a_document_larger_than_the_old_view_limit() {
    let mut peer=Core::join("Guest");
    peer.receive(1,&encode(&Message::Welcome {peer:1,width:1148,height:454}).unwrap());
    assert_eq!((peer.model.width(),peer.model.height()),(1148,454));
    assert_eq!(peer.model.state,"syncing");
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
fn every_texture_width_and_shape_is_the_same_picture_on_both_sides_and_for_who_joins_later() {
    assert_eq!(usize::from(libcollab::wire::TEXTURES), TEXTURES.len());
    let mut before = Canvas::new(200, 120);
    before.shape(&Shape::new(3, Style::Filled, 1, &[(150, 5), (190, 60)]), Paint { texture: 10, color: [40, 200, 60] });
    let mut host = Core::host("Father", before, 200, 120);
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
            // The one who draws sees the stroke whole; what everyone keeps is drawn from its segments.
            let ops = collab::stroke(tool, width, style, paint, &points);
            assert!((2..6).contains(&tool) || tool == 9 || ops.len() == 2, "{name}");
            assert!(tool < 2 || ops.len() == 1, "{name} is one step of undo");
            let mut mine = host.model.canvas.clone();
            match tool {
                0 | 1 => mine.stroke(&points, width, paint),
                5 => mine.fill_with(points[0], paint),
                9 => mine.shape(&Shape::new(tool, style, width, &points), paint),
                _ => mine.shape(&Shape::new(tool, style, width, &[points[0], points[2]]), paint),
            }
            let who = if row % 2 == 0 { &mut host } else { &mut child };
            who.submit_stroke(ops);
            sync(&mut host, &mut child, 7);
            assert!(host.model.canvas.same(&mine), "{texture} with {name} changes at its release");
            assert_eq!(host.model.canvas.digest(), child.model.canvas.digest(), "{texture} with {name}");
        }
    }
    host.submit(DrawOp::Undo);
    child.submit(DrawOp::Undo);
    let mut late = Core::join("Mother");
    host.connect(8);
    for _ in 0..4 { sync(&mut host, &mut child, 7); sync(&mut host, &mut late, 8); }
    assert!(late.model.canvas.materials().is_some());
    assert!(late.model.canvas.same(&host.model.canvas) && child.model.canvas.same(&host.model.canvas));
}
#[test]
fn a_text_is_the_same_picture_on_both_sides_and_one_undo_takes_all_of_it() {
    let mut before = Canvas::new(200, 120);
    before.shape(&Shape::new(3, Style::Filled, 1, &[(20, 5), (90, 60)]), Paint { texture: 10, color: [40, 200, 60] });
    let blank = before.digest();
    let mut host = Core::host("Father", before, 200, 120);
    let mut child = Core::join("Child");
    let sync = |host: &mut Core, child: &mut Core| for _ in 0..4 { carry(child, 1, host, 7); carry(host, 7, child, 1); };
    host.connect(7);
    sync(&mut host, &mut child);
    for texture in 0..TEXTURES.len() as u8 {
        // Two parts of one text, partly over what moves, with soft edges.
        let part = |y: i16| DrawOp::Letters { gesture: 0, texture, color: [250, 90, 30], x: 10, y, width: 150, height: 40,
            coverage: libcollab::coverage::pack(&(0..150 * 40).map(|i| (i / 7 % 16) as u8).collect::<Vec<_>>()).into() };
        child.submit_stroke(vec![part(12), part(52)]);
        sync(&mut host, &mut child);
        assert_ne!(child.model.canvas.digest(), blank);
        assert_eq!(host.model.canvas.digest(), child.model.canvas.digest(), "{texture}");
        child.submit(DrawOp::Undo);
        sync(&mut host, &mut child);
        assert_eq!((host.model.canvas.digest(), child.model.canvas.digest()), (blank, blank), "{texture}");
    }
    // One whose letters are not as many as its pixels ends its writer's connection, and changes nothing.
    child.submit(DrawOp::Letters { gesture: 1, texture: 0, color: [0; 3], x: 0, y: 0, width: 9, height: 9, coverage: [0xff, 9].into() });
    sync(&mut host, &mut child);
    assert!(host.model.peers.is_empty() && host.model.canvas.digest() == blank);
}
#[test]
fn letters_that_an_undo_took_back_leave_every_log_and_a_later_join_is_the_same() {
    let mut host = Core::host("Father", Canvas::new(200, 120), 200, 120);
    let (mut child, mut late) = (Core::join("Child"), Core::join("Mother"));
    let sync = |host: &mut Core, child: &mut Core, conn| for _ in 0..4 { carry(child, 1, host, conn); carry(host, conn, child, 1); };
    host.connect(7);
    sync(&mut host, &mut child, 7);
    let text = |n: u8| DrawOp::Letters { gesture: 0, texture: 0, color: [n, 90, 30], x: 10, y: 5, width: 150, height: 100,
        coverage: libcollab::coverage::pack(&(0..150 * 100).map(|i| (i % 16) as u8).collect::<Vec<_>>()).into() };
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
    let blank = Canvas::new(8, 8);
    let hear = |peer: &mut Core, message: Message| peer.receive(1, &encode(&message).unwrap());
    for message in [Message::Welcome { peer: 1, width: 8, height: 8 }, Message::SyncChunk { offset: 0, data: blank.to_bytes() }, Message::SyncEnd] { hear(&mut peer, message); }
    let (mut mine, mut both) = (blank.clone(), blank.clone());
    mine.pencil(&[(2, 0), (2, 3)], [1, 2, 3]);
    both.pencil(&[(4, 0), (4, 3)], [4, 5, 6]);
    let theirs = both.clone();
    both.pencil(&[(2, 0), (2, 3)], [1, 2, 3]);
    peer.submit(pencil(2, [1, 2, 3]));
    assert!(peer.model.canvas.same(&blank) && peer.model.whole().same(&mine));
    // Somebody else's comes first, and the answer comes before the operation.
    hear(&mut peer, Message::Apply { global: 1, peer: 0, local: 1, op: pencil(4, [4, 5, 6]) });
    assert!(peer.model.canvas.same(&theirs) && peer.model.whole().same(&both));
    hear(&mut peer, Message::Ack { local: 1, global: 2 });
    assert!(peer.model.canvas.same(&theirs) && peer.model.whole().same(&both));
    hear(&mut peer, Message::Apply { global: 2, peer: 1, local: 1, op: pencil(2, [1, 2, 3]) });
    assert!(peer.model.canvas.same(&both) && peer.model.whole().same(&both));
    // An undo on its way counts too, also when the session ends before it arrives.
    peer.submit(DrawOp::Undo);
    assert!(peer.model.canvas.same(&both) && peer.model.whole().same(&theirs));
    peer.closed(1, "disconnected");
    assert!(peer.model.canvas.same(&theirs) && peer.model.whole().same(&theirs));
}
#[test]
fn a_second_welcome_ends_the_session_and_leaves_the_drawing_as_it_was() {
    let mut canvas = Canvas::new(8, 8);
    canvas.shape(&Shape::new(3, Style::Filled, 1, &[(1, 1), (5, 5)]), Paint { texture: 9, color: [0; 3] });
    let mut peer = Core::join("Child");
    for message in [Message::Welcome { peer: 1, width: 8, height: 8 }, Message::SyncChunk { offset: 0, data: canvas.to_bytes() }, Message::SyncEnd] {
        peer.receive(1, &encode(&message).unwrap());
    }
    assert_eq!(peer.model.state, "connected");
    peer.receive(1, &encode(&Message::Welcome { peer: 1, width: 4000, height: 3000 }).unwrap());
    assert_eq!((peer.model.state, peer.model.width(), peer.model.height()), ("disconnected", 8, 8));
    assert!(peer.model.canvas.same(&canvas));
}
#[test]
fn a_first_copy_with_a_wrong_layer_ends_the_join() {
    let mut canvas = Canvas::new(8, 8);
    canvas.shape(&Shape::new(3, Style::Filled, 1, &[(1, 1), (5, 5)]), Paint { texture: 9, color: [0; 3] });
    let good = canvas.to_bytes();
    let mut unknown = good.clone();
    *unknown.last_mut().unwrap() = 3;
    for (bytes, joins) in [(good.clone(), true), (unknown, false), (good[..good.len() - 1].to_vec(), false), (good[..100].to_vec(), false)] {
        let mut peer = Core::join("Child");
        peer.receive(1, &encode(&Message::Welcome { peer: 1, width: 8, height: 8 }).unwrap());
        peer.receive(1, &encode(&Message::SyncChunk { offset: 0, data: bytes }).unwrap());
        peer.receive(1, &encode(&Message::SyncEnd).unwrap());
        assert_eq!(peer.model.state == "connected", joins, "{}", peer.model.state);
        assert!(!joins || peer.model.canvas.same(&canvas));
    }
}
