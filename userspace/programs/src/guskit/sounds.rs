//! What the hands do, as sounds. After each turn of the window's loop `App::hear` looks at where every hand is, the
//! user's own and the others', and at what wobbles, and tells the synthesizer (`synth`). That plays on a thread of
//! its own, which sleeps while nothing moves. The drawing never waits for it: the two share a lock for as long as a
//! short list takes to copy.
//!
//! Without a sound device the thread finds none, and Gus Kit is as it is without sounds.
#[path = "sounds/synth.rs"]
mod synth;

use super::{jiggle::OWN, settings, App, Point, ERASER, FILL, PULL, REDO, SELECT, SIDEBAR, SOUNDS, TEXT, UNDO};
use libbreenix::audio::Output;
use libcollab::wire::{Change, Id};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use synth::{Cue, Hand, Sound, Synth, STEP};

/// How loud what somebody else does is, beside what this user does.
const OTHERS: f32 = 0.35;
/// How loud a shape is while it is drawn out, and a texture's own sound under a tool.
const DRAWN_OUT: f32 = 0.5;
const UNDER: f32 = 0.6;
/// How far to the side the canvas's edge sounds.
const ASIDE: f32 = 0.35;
/// How long after a failure the device is tried again.
const AGAIN: Duration = Duration::from_secs(3);
/// The steps of the synthesizer in one write: 2.7 ms.
const WRITE: usize = 4;
const LINE: usize = 2;

/// What each texture is of, by its place in `TEXTURES`. One that has no entry yet sounds like paper.
const OF: [Sound; 11] = [
    Sound::Paper, Sound::Crayon, Sound::Chalk, Sound::Spray, Sound::Brick, Sound::Stripes, Sound::Dots, Sound::Grass, Sound::Wood, Sound::Lava, Sound::Slime,
];
fn of(texture: u8) -> Sound { OF.get(usize::from(texture)).copied().unwrap_or(Sound::Paper) }
/// What a tool sounds like while it draws with a texture, and how strongly.
fn voices(tool: usize, texture: u8) -> [Option<(Sound, f32)>; 2] {
    let own = match tool { 0 => Sound::Pencil, 1 => Sound::Brush, ERASER => return [Some((Sound::Eraser, 1.0)), None], FILL | TEXT | PULL | SELECT => return [None; 2], _ => return [Some((of(texture), DRAWN_OUT)), None] };
    match of(texture) {
        Sound::Paper => [Some((own, 1.0)), None],
        // These are tools themselves.
        sound @ (Sound::Crayon | Sound::Chalk | Sound::Spray) => [Some((sound, 1.0)), None],
        sound => [Some((own, UNDER)), Some((sound, UNDER))],
    }
}
/// What it sounds like when what a tool drew is on the drawing. A pen that is lifted makes no sound.
fn put(tool: usize, texture: u8, size: f32, gain: f32, pan: f32) -> Option<Cue> {
    match tool {
        0 | 1 | ERASER | PULL | SELECT => None,
        FILL => Some(Cue::Pours { sound: of(texture), gain, pan }),
        _ => Some(Cue::Lands { sound: of(texture), size, gain: gain * 0.7, pan }),
    }
}

/// Something that moves, as the window sees it now.
struct Mover {
    key: u64,
    sound: Sound,
    at: [f32; 2],
    size: f32,
    gain: f32,
    /// How far it has come, for what says so itself; else that is how far `at` has.
    travel: Option<f32>,
    /// What there is to hear when it is let go, and whether somebody holds it.
    then: Option<Cue>,
    held: bool,
}
struct Known { hand: Hand, then: Option<Cue>, held: bool }

/// What the thread has not taken in yet.
#[derive(Default)]
struct News { hands: Option<Vec<Hand>>, cues: Vec<Cue> }
#[derive(Default)]
struct Shared { news: Mutex<News>, wake: Condvar }
impl Shared { fn news(&self) -> MutexGuard<'_, News> { self.news.lock().unwrap_or_else(PoisonError::into_inner) } }

#[derive(Default)]
pub struct Sounds {
    /// Whether there are any, which the menu item turns.
    pub on: bool,
    file: Option<PathBuf>,
    known: Vec<Known>,
    /// The hands that the thread was told of last.
    told: Vec<Hand>,
    /// What happened since the last look.
    cues: Vec<Cue>,
    /// The thread's side, once there was something to hear.
    shared: Option<Arc<Shared>>,
}
impl Sounds {
    /// On, unless the user turned them off, now or in an earlier run.
    pub fn new(home: PathBuf) -> Self {
        let file = home.join(settings::FILE);
        let off = settings::get(&file, "sounds").as_deref() == Some("off");
        Self { on: !off, file: Some(file), ..Self::default() }
    }
    /// Turn them on or off, and keep that for the next run.
    fn turn(&mut self) -> Result<(), String> {
        self.on = !self.on;
        if !self.on { self.say(Vec::new(), Vec::new()); }
        let Some(file) = &self.file else { return Ok(()) };
        settings::put(file, "sounds", if self.on { "on" } else { "off" }).map_err(|e| format!("Sounds: this choice was not saved: {e}"))
    }
    fn play(&mut self, cue: Cue) { if self.on { self.cues.push(cue); } }

    /// Take in what moves now. `pan` says how far to the side a place of the drawing is, and `large` how large a pixel of
    /// it shows.
    fn look(&mut self, movers: Vec<Mover>, large: f32, pan: impl Fn(f32) -> f32) {
        let mut cues = std::mem::take(&mut self.cues);
        let mut known = Vec::with_capacity(movers.len());
        for Mover { key, sound, at, size, gain, travel, then, held } in movers {
            let old = self.known.iter().position(|k| (k.hand.key, k.hand.sound) == (key, sound)).map(|i| self.known.swap_remove(i));
            let was = old.as_ref().map_or(0.0, |k| k.hand.travel);
            let came = old.as_ref().map_or(0.0, |k| (at[0] - k.hand.at[0]).hypot(at[1] - k.hand.at[1]) * large);
            // What nobody holds any more is still as loud as it was in the hand.
            let gain = if held { gain } else { old.as_ref().map_or(gain, |k| k.hand.gain) };
            if !held && old.as_ref().is_some_and(|k| k.held) { cues.extend(then); }
            let hand = Hand { key, sound, at, travel: travel.unwrap_or(was + came), size, gain, pan: pan(at[0]) };
            known.push(Known { hand, then, held });
        }
        // What is left has gone, and whoever had it let go.
        cues.extend(self.known.drain(..).filter(|k| k.held).filter_map(|k| k.then));
        let hands: Vec<Hand> = known.iter().map(|k| k.hand).collect();
        self.known = known;
        self.say(hands, cues);
    }
    /// Tell the thread, if there is news for it.
    fn say(&mut self, hands: Vec<Hand>, cues: Vec<Cue>) {
        if self.shared.is_none() {
            // A hand that has not moved is nothing to hear yet.
            if cues.is_empty() && hands.iter().all(|h| h.travel == 0.0) { return; }
            let shared = Arc::<Shared>::default();
            let theirs = shared.clone();
            // Without a thread there are no sounds; the next one tries again.
            if std::thread::Builder::new().name("guskit-sounds".into()).spawn(move || play(&theirs)).is_err() { return; }
            self.shared = Some(shared);
        }
        let Some(shared) = self.shared.as_ref().filter(|_| !cues.is_empty() || hands != self.told) else { return };
        self.told.clone_from(&hands);
        let mut news = shared.news();
        news.hands = Some(hands);
        news.cues.extend(cues);
        drop(news);
        shared.wake.notify_one();
    }
}
fn aside(x: f32, wide: f32) -> f32 { (2.0 * x / wide.max(1.0) - 1.0).clamp(-1.0, 1.0) * ASIDE }

/// Play what there is to hear, and sleep while there is nothing.
fn play(shared: &Shared) {
    let seed = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |t| t.subsec_nanos());
    let mut synth = Synth::new(seed());
    let (mut output, mut tried) = (None::<Output>, None::<Instant>);
    loop {
        let news = {
            let mut news = shared.news();
            while news.hands.is_none() && !synth.sounds() { news = shared.wake.wait(news).unwrap_or_else(PoisonError::into_inner); }
            std::mem::take(&mut *news)
        };
        if let Some(hands) = news.hands { synth.hands(&hands); }
        for cue in news.cues { synth.play(cue); }
        if !synth.sounds() { continue; }
        if output.is_none() && tried.is_none_or(|t| t.elapsed() >= AGAIN) { (output, tried) = (Output::open().ok(), Some(Instant::now())); }
        let Some(device) = &output else {
            // Nobody hears it, so it is not made.
            synth = Synth::new(seed());
            continue;
        };
        let mut samples = [0i16; WRITE * STEP * 2];
        for (frames, part) in samples.chunks_exact_mut(STEP * 2).zip(std::iter::repeat_with(|| synth.next())) {
            for (to, x) in frames.iter_mut().zip(part.iter().flatten()) { *to = (x * 32767.0) as i16; }
        }
        // It waits for room, 16 ms ahead of what is heard, which keeps this thread in time.
        let mut left = &samples[..];
        while !left.is_empty() {
            match device.write(left) { Ok(taken) if taken > 0 => left = &left[taken..], _ => { output = None; break; } }
        }
    }
}

impl App {
    /// Do what a menu item says, with its sound.
    pub fn command(&mut self, action: u16) {
        match action {
            SOUNDS => return if let Err(why) = self.sounds.turn() { self.message = why; },
            SIDEBAR => return self.turn_sidebar(),
            UNDO => self.sounds.play(Cue::Undo { gain: 1.0 }),
            REDO => self.sounds.play(Cue::Redo { gain: 1.0 }),
            _ => {}
        }
        self.action(action);
    }
    /// Take in what the hands do now.
    pub fn hear(&mut self) {
        let splashes = self.jiggle.splashes();
        if !self.sounds.on { return; }
        let view = self.view;
        let aside = move |x: f32| aside(view.exact_spot((x, 0.0)).0 - view.window.x as f32, view.window.w as f32);
        let mut movers = Vec::new();
        let mut draws = |owner: u8, tool: usize, texture: u8, width: i32, points: &[Point], gain: f32, then: bool| {
            let (Some(first), Some(last)) = (points.first(), points.last()) else { return };
            let at = [last.0 as f32, last.1 as f32];
            let then = then.then(|| put(tool, texture, (at[0] - first.0 as f32).hypot(at[1] - first.1 as f32).max(20.0), gain, aside(at[0]))).flatten();
            // A fill has nothing to hear until it is done.
            let voices = if tool == FILL && then.is_some() { [Some((Sound::Paper, 0.0)), None] } else { voices(tool, texture) };
            for (i, (sound, part)) in voices.into_iter().flatten().enumerate() {
                let size = if tool >= LINE && tool != ERASER { 12.0 } else { width as f32 };
                movers.push(Mover { key: u64::from(owner) << 8 | i as u64, sound, at, size, gain: gain * part, travel: None, then: then.filter(|_| i == 0), held: true });
            }
        };
        if let Some(points) = self.drawing() { draws(OWN, self.tool, self.texture, self.chosen().width, points, 1.0, false); }
        for (owner, presence, points) in self.cursors.hands() {
            draws(owner, presence.tool.into(), presence.paint.texture, presence.width.into(), points, OTHERS, true);
        }
        // What the Select tool moves or pulls at, by the pointer; an arrow key moves the middle of it.
        let mine = self.select.changes().map(|(id, change)| (OWN, (id, change), self.select.drags().then_some(self.aim), 1.0));
        let theirs = self.cursors.hands().filter_map(|(owner, presence, _)| { let (id, change) = presence.held.as_ref()?; Some((owner, (*id, change), presence.at, OTHERS)) });
        movers.extend(mine.into_iter().chain(theirs).filter_map(|(owner, held, at, gain)| self.drags(owner, held, at, gain, aside)));
        // What flows is as loud as it is fast, has more and larger bubbles where it is pushed together, and slaps where it
        // runs up against a side.
        for (from, body) in self.jiggle.sways().map(|body| (1, body)).chain(self.slosh.sways().map(|body| (3, body))) {
            let sound = if body.lava { Sound::Lava } else { Sound::Slime };
            let (key, pan) = (from << 32 | u64::from(body.lava) << 40 | u64::from(body.id), aside(body.at[0]));
            // Once it is let go it goes on as loud as whoever held it.
            let gain = match body.held { Some(OWN) => 1.0, Some(_) => OTHERS, None => self.sounds.known.iter().find(|k| k.hand.key == key).map_or(OTHERS, |k| k.hand.gain) };
            for slap in &body.slaps { self.sounds.cues.push(Cue::Lands { sound, size: body.size, gain: gain * slap, pan }); }
            let then = Some(Cue::Lands { sound, size: body.size, gain, pan });
            movers.push(Mover { key, sound, at: body.at, size: 12.0 * (1.0 + 2.0 * body.wet), gain, travel: Some(body.way), then, held: body.held.is_some() });
        }
        for (owner, at) in splashes { self.sounds.play(Cue::Splash { gain: if owner == OWN { 1.0 } else { OTHERS }, pan: aside(at.0 as f32) }); }
        self.sounds.look(movers, view.middle().1 as f32 / 100.0, aside);
    }
    /// A thing of the drawing in somebody's hand. Another look is nothing to hear.
    fn drags(&self, owner: u8, (id, change): (Id, &Change), at: Option<Point>, gain: f32, aside: impl Fn(f32) -> f32) -> Option<Mover> {
        // What flows in one is heard by itself.
        if matches!(change, Change::Look(_) | Change::Remove) || self.slosh.has(id) { return None; }
        let (now, thing) = (self.shown(id)?.place(), self.canvas().thing(id)?);
        let (sound, extent) = (of(thing.paint().texture), now.w.max(now.h) as f32);
        let at = at.map_or([now.x as f32 + now.w as f32 / 2.0, now.y as f32 + now.h as f32 / 2.0], |at| [at.0 as f32, at.1 as f32]);
        let then = Some(Cue::Lands { sound, size: extent, gain: gain * 0.6, pan: aside(at[0]) });
        Some(Mover { key: 2 << 32 | u64::from(owner), sound, at, size: (extent / 8.0).clamp(4.0, 40.0), gain, travel: None, then, held: true })
    }
    /// What this user drew is on the drawing now.
    pub fn hear_put(&mut self) {
        if let Some(cue) = put(self.tool, self.texture, 60.0, 1.0, 0.0) { self.sounds.play(cue); }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::{canvas::{shape::{Style, CIRCLE}, textures::Paint}, collab, tests::canvas_area_app, select::Grip, Drawing}, *};

    /// In the place of the thread: it plays what the app tells.
    struct Ear { synth: Synth, now: Instant }
    impl Ear {
        fn new(app: &mut App) -> Self {
            app.sounds = Sounds { on: true, shared: Some(Arc::default()), ..Sounds::default() };
            Self { synth: Synth::new(7), now: Instant::now() }
        }
        /// One turn of the window's loop, 16 ms after the last, and how loud what is heard in it is.
        fn turn(&mut self, app: &mut App) -> f32 {
            self.now += Duration::from_millis(16);
            app.feel(self.now);
            app.wobble(self.now);
            app.follow(self.now, &mut None);
            app.hear();
            let news = std::mem::take(&mut *app.sounds.shared.as_ref().unwrap().news());
            if let Some(hands) = news.hands { self.synth.hands(&hands); }
            for cue in news.cues { self.synth.play(cue); }
            (0..24).flat_map(|_| self.synth.next()).flatten().map(|x| x * x).sum::<f32>().sqrt()
        }
        fn sounds(&self) -> Vec<Sound> { self.synth.rubs() }
    }
    const QUIET: f32 = 1e-3;
    /// Put a filled circle of slime round (100, 100).
    fn slime(app: &mut App) { app.put(collab::stroke(CIRCLE, 1, Style::Filled, Paint { texture: 10, color: [60, 200, 70] }, &[(100, 100), (150, 100)])); }

    #[test]
    fn a_stroke_is_heard_while_the_hand_moves_and_by_its_tool_and_texture() {
        let mut app = canvas_area_app(1);
        let mut ear = Ear::new(&mut app);
        for (tool, texture, expected) in [(0, 0, vec![Sound::Pencil]), (1, 0, vec![Sound::Brush]), (ERASER, 10, vec![Sound::Eraser]), (0, 3, vec![Sound::Spray]),
            (1, 8, vec![Sound::Brush, Sound::Wood]), (3, 4, vec![Sound::Brick]), (FILL, 10, vec![])] {
            (app.tool, app.texture) = (tool, texture);
            app.stroke = Some(vec![(50, 50)]);
            assert!(ear.turn(&mut app) < QUIET, "a press alone, with {tool}");
            let loud = (0..20).map(|i| { app.reach((50 + 9 * i, 60)); ear.turn(&mut app) }).last().unwrap();
            assert_eq!((ear.sounds(), loud > 0.02), (expected.clone(), !expected.is_empty()), "{tool} with {texture}: {loud}");
            assert!((0..30).map(|_| ear.turn(&mut app)).last().unwrap() < QUIET, "a hand that waits with {tool}");
            app.stroke = None;
            // What is done is one step more, and a pen that is lifted is none to hear.
            app.hear_put();
            assert_eq!(ear.turn(&mut app) > QUIET, tool == 3 || tool == FILL, "{tool} is done");
            for _ in 0..70 { ear.turn(&mut app); }
            assert!(!ear.synth.sounds());
        }
        assert_eq!(OF.len(), super::super::TEXTURES.len(), "each texture has a sound");
    }

    #[test]
    fn slime_is_heard_as_long_as_it_wobbles_and_the_menu_item_silences_it_for_good() {
        let mut app = canvas_area_app(1);
        slime(&mut app);
        let mut ear = Ear::new(&mut app);
        app.tool = PULL;
        let pull = |app: &mut App, ear: &mut Ear| {
            for i in 0..30 { app.jiggle.held = Some(((130, 100), (130 + 4 * i, 100))); ear.turn(app); }
            app.jiggle.held = None;
            ear.turn(app)
        };
        assert!(pull(&mut app, &mut ear) > 0.02);
        let heard: Vec<f32> = std::iter::from_fn(|| app.jiggle.busy().then(|| ear.turn(&mut app))).collect();
        assert!(heard.len() > 60 && heard[..60].iter().all(|x| *x > QUIET), "{heard:?}");
        for _ in 0..40 { ear.turn(&mut app); }
        assert!(!ear.synth.sounds());
        // A press beside it splashes.
        app.jiggle.held = Some(((300, 300), (300, 300)));
        assert!(ear.turn(&mut app) > QUIET);
        app.jiggle.held = None;
        while app.jiggle.busy() || ear.synth.sounds() { ear.turn(&mut app); }

        let home = std::env::temp_dir().join(format!("guskit-sounds-{}", std::process::id()));
        app.sounds.file = Some(home.join(settings::FILE));
        app.command(SOUNDS);
        app.command(UNDO);
        assert!(pull(&mut app, &mut ear) < QUIET && app.message.is_empty(), "{}", app.message);
        assert!(!Sounds::new(home.clone()).on, "the next run has none either");
        app.command(SOUNDS);
        assert!(app.sounds.on && Sounds::new(home.clone()).on);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_shape_in_the_hand_sounds_like_what_it_is_filled_with() {
        let mut app = canvas_area_app(1);
        slime(&mut app);
        let mut ear = Ear::new(&mut app);
        app.tool = SELECT;
        let id = app.canvas().shows((100, 100), 0).unwrap();
        let thing = app.canvas().thing(id).map(|thing| (**thing).clone()).unwrap();
        app.select.press(id, Grip::Move, (100, 100), thing, None);
        assert!(ear.turn(&mut app) < QUIET, "a press alone");
        let go = |app: &mut App, ear: &mut Ear, i: i32| { app.aim = (100 + 6 * i, 100); app.select.go(app.aim, false, &app.view); app.bring_up(); ear.turn(app) };
        let own: f32 = (0..40).map(|i| go(&mut app, &mut ear, i)).sum();
        assert_eq!(ear.sounds(), [Sound::Slime]);
        // It flows on in a hand that waits, for a few seconds.
        let on: Vec<f32> = std::iter::from_fn(|| app.slosh.busy().then(|| ear.turn(&mut app))).take(400).collect();
        assert!((60..400).contains(&on.len()) && on[..60].iter().all(|x| *x > QUIET), "{on:?}");
        assert!((0..60).map(|_| ear.turn(&mut app)).last().unwrap() < QUIET, "a hand that waits");
        let held = app.select.changes().map(|(id, change)| (id, change.clone()));
        app.select.release();
        app.commit();
        app.bring_up();
        assert!(ear.turn(&mut app) > QUIET, "it lands");
        for _ in 0..150 { ear.turn(&mut app); }
        assert!(!ear.synth.sounds());

        // The same in somebody else's hand.
        app.session = Some(collab::session_fixture(collab::Core::host("Host", app.canvas().clone())));
        let theirs: f32 = (0..40).map(|i| {
            let model = &mut app.session.as_mut().unwrap().core.model;
            model.pointers.insert(3, libcollab::wire::Presence { at: Some((100 + 6 * i, 100)), tool: SELECT as u8, held: held.clone(), ..Default::default() });
            model.moved.insert(3);
            ear.turn(&mut app)
        }).sum();
        assert_eq!(ear.sounds(), [Sound::Slime]);
        assert!(theirs > 40.0 * QUIET && theirs < own * 0.6, "{theirs} beside {own}");
    }

    #[test]
    fn what_another_one_draws_is_heard_too_and_quieter() {
        let mut app = canvas_area_app(1);
        let mut ear = Ear::new(&mut app);
        app.stroke = Some(vec![(50, 50)]);
        let own: f32 = (0..40).map(|i| { app.reach((50 + 9 * i, 60)); ear.turn(&mut app) }).sum();
        app.stroke = None;
        for _ in 0..30 { ear.turn(&mut app); }
        app.session = Some(collab::session_fixture(collab::Core::host("Host", Drawing::default())));
        let mut show = |app: &mut App, points: Vec<Point>, tool: u8| {
            let model = &mut app.session.as_mut().unwrap().core.model;
            model.pointers.insert(3, libcollab::wire::Presence { tool, points, ..Default::default() });
            model.moved.insert(3);
            ear.turn(app)
        };
        let theirs: f32 = (0..40).map(|i| show(&mut app, vec![(50, 50), (50 + 9 * i, 60)], 0)).sum();
        assert!(theirs > 40.0 * QUIET && theirs < own * 0.6, "{theirs} beside {own}");
        // A shape lands when they let go of it.
        for _ in 0..40 { show(&mut app, vec![(50, 50), (90, 90)], 3); }
        assert!(show(&mut app, vec![(50, 50), (90, 90)], 3) < QUIET);
        assert!(show(&mut app, Vec::new(), 3) > QUIET);
    }
}
