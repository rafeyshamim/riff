//! The pet: a small ASCII friend in the corner (on when `[pet] name` is set).
//!
//! ```text
//! player state / keys ──▶ Pet::observe / Pet::event ──▶ short reactions + bubbles
//! every redraw (250 ms) ─▶ Pet::tick ─▶ mood (dance, sleep, …) ─▶ Pet::view ─▶ ui.rs
//! ```
//!
//! Pure logic: no drawing, no threads, no timers of its own. Time comes in as
//! `now`, so tests can fast-forward. Art lives in `kinds/`, words in `lines.rs`.

pub mod kinds;
pub mod lines;
pub mod rng;
pub mod species;

use std::time::{Duration, Instant};

use crate::{player::PlayerState, settings::PetSettings};
use lines::Topic;
use rng::Rng;
use species::{Anim, Frame, Species};

/// How long a speech bubble stays.
const BUBBLE_TIME: Duration = Duration::from_secs(5);
/// Quiet time between bubbles the pet says by itself (direct actions skip it).
const TALK_GAP: Duration = Duration::from_secs(45);
/// Paused (or nothing played) this long → falls asleep.
const SLEEP_AFTER: Duration = Duration::from_secs(5 * 60);
/// A song changed within this time of starting = skipped.
const SKIP_WITHIN: Duration = Duration::from_secs(20);
/// At most one "sad" reaction per this time (errors can repeat every second).
const ERROR_GAP: Duration = Duration::from_secs(60);
/// While synced lyrics show: sings this long, then dances, in a loop.
const SING_CYCLE: u64 = 18;
const SING_PART: u64 = 8;

/// Things that happen to the pet besides player changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetEvent {
    Liked,
    Petted,
    Error,
}

/// What to draw right now.
#[derive(Debug, Clone, PartialEq)]
pub struct PetView<'a> {
    pub frame: &'static Frame,
    /// Columns of the widest frame (center by this, so the pet does not wobble).
    pub width: usize,
    pub bubble: Option<&'a str>,
    pub name: &'a str,
}

#[derive(Debug)]
pub struct Pet {
    name: String,
    species: &'static Species,
    talk: bool,
    rng: Rng,
    /// A short reaction (happy, surprised, …) and until when it lasts.
    reaction: Option<(Anim, Instant)>,
    /// The animation on screen and since when (frames count from there).
    shown: Anim,
    shown_since: Instant,
    bubble: Option<(String, Instant)>,
    last_talk: Option<Instant>,
    /// `None` while music plays.
    quiet_since: Option<Instant>,
    song_since: Option<Instant>,
    song: String,
    artist: String,
    next_fidget: Instant,
    next_hum: Instant,
    next_chat: Instant,
    last_error: Option<Instant>,
}

impl Pet {
    pub fn new(settings: &PetSettings, now: Instant) -> Self {
        let species = species::by_id(settings.kind).unwrap_or(species::ALL[0]);
        let mut pet = Self {
            name: settings.name.clone(),
            species,
            talk: settings.talk,
            rng: Rng::new(),
            reaction: None,
            shown: Anim::Idle,
            shown_since: now,
            bubble: None,
            last_talk: None,
            quiet_since: Some(now),
            song_since: None,
            song: String::new(),
            artist: String::new(),
            next_fidget: now + Duration::from_secs(8),
            next_hum: now + Duration::from_secs(40),
            next_chat: now + Duration::from_secs(150),
            last_error: None,
        };
        pet.react(Anim::Happy, Duration::from_millis(2400), now);
        pet.say(Topic::Hello, 100, true, now);
        pet
    }

    /// Reacts to a change of the player state (song, pause, volume).
    pub fn observe(&mut self, old: &PlayerState, new: &PlayerState, now: Instant) {
        if !new.title.is_empty() {
            self.song.clone_from(&new.title);
            self.artist.clone_from(&new.artist);
        }
        if !new.item_id.is_empty() && new.item_id != old.item_id {
            let skipped = !old.item_id.is_empty()
                && self.song_since.is_some_and(|at| now.duration_since(at) < SKIP_WITHIN);
            self.song_since = Some(now);
            if skipped {
                self.react(Anim::Surprised, Duration::from_millis(1500), now);
                self.say(Topic::Skipped, 50, false, now);
            } else if new.playing {
                self.say(Topic::NewSong, 30, false, now);
            }
        }
        if new.playing {
            self.quiet_since = None;
        } else if self.quiet_since.is_none() {
            self.quiet_since = Some(now);
            if old.playing && old.item_id == new.item_id {
                self.say(Topic::Paused, 25, false, now);
            }
        }
        if new.volume >= 0.9 && old.volume < 0.9 && old.ready {
            self.react(Anim::Surprised, Duration::from_millis(1500), now);
            self.say(Topic::Loud, 60, false, now);
        } else if new.volume <= 0.0 && old.volume > 0.0 && old.ready {
            self.say(Topic::Muted, 60, false, now);
        }
    }

    pub fn event(&mut self, event: PetEvent, now: Instant) {
        match event {
            PetEvent::Liked => {
                self.react(Anim::Happy, Duration::from_millis(2400), now);
                self.say(Topic::Liked, 100, true, now);
            }
            PetEvent::Petted => {
                self.react(Anim::Happy, Duration::from_millis(2400), now);
                self.say(Topic::Petted, 100, true, now);
            }
            PetEvent::Error => {
                if self.last_error.is_some_and(|at| now.duration_since(at) < ERROR_GAP) {
                    return;
                }
                self.last_error = Some(now);
                self.react(Anim::Sad, Duration::from_secs(4), now);
                self.say(Topic::Error, 50, false, now);
            }
        }
    }

    /// Called on every redraw: picks the mood and does random little things.
    /// `singing`: synced lyrics are on screen. `hour`: local hour (0–23).
    pub fn tick(&mut self, playing: bool, singing: bool, hour: u32, now: Instant) {
        if self.bubble.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.bubble = None;
        }
        if self.reaction.is_some_and(|(_, until)| now >= until) {
            self.reaction = None;
        }
        let asleep =
            !playing && self.quiet_since.is_some_and(|at| now.duration_since(at) >= SLEEP_AFTER);
        let mood = if playing {
            let since_song = self.song_since.map_or(0, |at| now.duration_since(at).as_secs());
            if singing && since_song % SING_CYCLE < SING_PART { Anim::Sing } else { Anim::Dance }
        } else if asleep {
            Anim::Sleep
        } else {
            Anim::Idle
        };

        // Little surprises so it never feels like a loop.
        if self.reaction.is_none() {
            if mood == Anim::Idle && now >= self.next_fidget {
                let length = self.animation_length(Anim::Fidget);
                self.react(Anim::Fidget, length, now);
                self.next_fidget = now + Duration::from_secs(15 + self.rng.below(30));
            } else if mood == Anim::Dance && now >= self.next_hum {
                self.react(Anim::Sing, Duration::from_secs(4), now);
                self.say(Topic::Singing, 20, false, now);
                self.next_hum = now + Duration::from_secs(30 + self.rng.below(40));
            }
        }
        if now >= self.next_chat {
            self.next_chat = now + Duration::from_secs(120 + self.rng.below(240));
            let topic = if asleep {
                Topic::Sleepy
            } else if hour < 5 {
                Topic::LateNight
            } else {
                Topic::Idle
            };
            self.say(topic, 40, false, now);
        }

        let anim = self.reaction.map_or(mood, |(anim, _)| anim);
        if anim != self.shown {
            self.shown = anim;
            self.shown_since = now;
        }
    }

    pub fn view(&self, now: Instant) -> PetView<'_> {
        let animation = self.species.animation(self.shown);
        let elapsed = now.saturating_duration_since(self.shown_since).as_millis() as u64;
        let index = (elapsed / animation.frame_ms.max(1)) as usize % animation.frames.len().max(1);
        PetView {
            frame: &animation.frames[index.min(animation.frames.len() - 1)],
            width: self.species.width(),
            bubble: self.bubble.as_ref().map(|(text, _)| text.as_str()),
            name: &self.name,
        }
    }

    fn react(&mut self, anim: Anim, length: Duration, now: Instant) {
        self.reaction = Some((anim, now + length));
    }

    /// One full run of an animation.
    fn animation_length(&self, anim: Anim) -> Duration {
        let animation = self.species.animation(anim);
        Duration::from_millis(animation.frame_ms * animation.frames.len() as u64)
    }

    /// Says a line of `topic` with `percent`% chance. `direct`: the user did
    /// something, so the quiet time between bubbles does not apply.
    fn say(&mut self, topic: Topic, percent: u64, direct: bool, now: Instant) {
        if !self.talk
            || (!direct && self.last_talk.is_some_and(|at| now.duration_since(at) < TALK_GAP))
            || !self.rng.chance(percent)
        {
            return;
        }
        // Idle chatter mixes in the pet's own lines ("*purrs*").
        let own = self.species.idle_lines;
        let line = if topic == Topic::Idle && !own.is_empty() && self.rng.chance(50) {
            self.rng.pick(own)
        } else {
            self.rng.pick(lines::lines(topic))
        };
        let text = lines::fill(line, &self.name, &self.song, &self.artist);
        self.bubble = Some((text, now + BUBBLE_TIME));
        self.last_talk = Some(now);
    }
}

/// The local hour (0–23), for "it's late…". 12 if it cannot be read.
pub fn local_hour() -> u32 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    // SAFETY: localtime_r only writes into `tm`, which lives on this stack.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&now, &mut tm).is_null() };
    if ok { tm.tm_hour.clamp(0, 23) as u32 } else { 12 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pet(talk: bool) -> (Pet, Instant) {
        let now = Instant::now();
        let settings = PetSettings { name: "Koki".into(), kind: "cat", talk };
        let mut pet = Pet::new(&settings, now);
        pet.rng = Rng::seeded(7);
        (pet, now)
    }

    fn playing(id: &str) -> PlayerState {
        PlayerState {
            ready: true,
            playing: true,
            item_id: id.into(),
            title: format!("Song {id}"),
            volume: 0.5,
            ..PlayerState::default()
        }
    }

    #[test]
    fn says_hello_and_is_happy_at_start() {
        let (mut pet, now) = pet(true);
        pet.tick(false, false, 12, now);
        assert!(pet.view(now).bubble.is_some());
        assert_eq!(pet.shown, Anim::Happy);
        // The bubble and the reaction end.
        let later = now + Duration::from_secs(6);
        pet.tick(false, false, 12, later);
        assert!(pet.view(later).bubble.is_none());
        assert_ne!(pet.shown, Anim::Happy);
    }

    #[test]
    fn quiet_pet_never_talks() {
        let (mut pet, now) = pet(false);
        pet.event(PetEvent::Petted, now);
        assert!(pet.view(now).bubble.is_none());
        assert_eq!(pet.reaction.map(|r| r.0), Some(Anim::Happy)); // still reacts
    }

    #[test]
    fn dances_sleeps_and_notices_skips() {
        let (mut pet, start) = pet(true);
        let t = |s: u64| start + Duration::from_secs(s);
        let idle = PlayerState { ready: true, volume: 0.5, ..PlayerState::default() };
        pet.observe(&idle, &playing("1"), t(3));
        pet.tick(true, false, 12, t(3));
        assert_eq!(pet.shown, Anim::Dance);
        // Next song after 5 s: skipped → surprised.
        pet.observe(&playing("1"), &playing("2"), t(8));
        pet.tick(true, false, 12, t(8));
        assert_eq!(pet.shown, Anim::Surprised);
        // Synced lyrics → sings at the start of the cycle.
        pet.tick(true, true, 12, t(10));
        assert_eq!(pet.shown, Anim::Sing);
        // Paused for more than 5 minutes → sleeps.
        let mut paused = playing("2");
        paused.playing = false;
        pet.observe(&playing("2"), &paused, t(20));
        pet.tick(false, false, 12, t(20 + 301));
        assert_eq!(pet.shown, Anim::Sleep);
    }

    #[test]
    fn errors_are_rate_limited_and_bubbles_are_spaced() {
        let (mut pet, start) = pet(true);
        let t = |s: u64| start + Duration::from_secs(s);
        pet.event(PetEvent::Error, t(1));
        let first = pet.last_error;
        pet.event(PetEvent::Error, t(2));
        assert_eq!(pet.last_error, first);
        // A self-started bubble right after another one is not allowed.
        pet.last_talk = Some(t(3));
        pet.bubble = None;
        pet.say(Topic::Idle, 100, false, t(4));
        assert!(pet.bubble.is_none());
        pet.say(Topic::Petted, 100, true, t(4));
        assert!(pet.bubble.is_some());
    }

    #[test]
    fn frames_loop_without_panicking() {
        let (mut pet, start) = pet(true);
        for second in 0..2000 {
            let now = start + Duration::from_millis(second * 250);
            pet.tick(second % 3 == 0, second % 5 == 0, (second % 24) as u32, now);
            let view = pet.view(now);
            assert_eq!(view.frame.len(), species::HEIGHT);
        }
        assert!((0..24).contains(&local_hour()));
    }
}
