//! What a pet looks like: its animations, as ASCII frames.
//!
//! ## Adding a new pet
//! 1. Copy `kinds/cat.rs` to `kinds/<id>.rs` and draw your frames.
//! 2. Add `pub mod <id>;` in `kinds/mod.rs` and its constant to [`ALL`] below.
//! 3. `cargo test` checks the art (size, characters) for you.
//!
//! Only `idle` is required: any animation left empty uses `idle` instead.

use super::kinds;

/// Biggest frame: columns × rows (the pet lives in a small corner).
pub const MAX_WIDTH: usize = 12;
pub const HEIGHT: usize = 4;

/// One picture: exactly [`HEIGHT`] lines, each at most [`MAX_WIDTH`] columns.
pub type Frame = [&'static str; HEIGHT];

/// An animation: its frames, shown one after another in a loop.
#[derive(Debug, Clone, Copy)]
pub struct Animation {
    pub frames: &'static [Frame],
    /// How long each frame stays on screen.
    pub frame_ms: u64,
}

impl Animation {
    /// "This pet has no such animation": use it for any you do not draw.
    #[allow(dead_code)] // every pet so far draws them all
    pub const NONE: Animation = Animation { frames: &[], frame_ms: 500 };
}

/// What the pet is doing (picks the animation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anim {
    /// Sitting around (blinks, tail moves now and then).
    Idle,
    /// Music is playing.
    Dance,
    /// Synced lyrics are on screen: sings along.
    Sing,
    /// Paused for a long time.
    Sleep,
    /// Liked song, being petted, hello.
    Happy,
    /// Something went wrong.
    Sad,
    /// A song was skipped, very loud volume.
    Surprised,
    /// Small random moves so the pet never looks frozen (look around, stretch).
    Fidget,
}

/// A kind of pet.
#[derive(Debug)]
pub struct Species {
    /// Name in the config file (`kind = "cat"`), lowercase.
    pub id: &'static str,
    pub idle: Animation,
    pub dance: Animation,
    pub sing: Animation,
    pub sleep: Animation,
    pub happy: Animation,
    pub sad: Animation,
    pub surprised: Animation,
    pub fidget: Animation,
    /// Extra things only this pet says when idle ("*purrs*"); may be empty.
    pub idle_lines: &'static [&'static str],
}

impl Species {
    /// The animation for `anim`, or `idle` if this pet has none.
    pub fn animation(&self, anim: Anim) -> &Animation {
        let wanted = match anim {
            Anim::Idle => &self.idle,
            Anim::Dance => &self.dance,
            Anim::Sing => &self.sing,
            Anim::Sleep => &self.sleep,
            Anim::Happy => &self.happy,
            Anim::Sad => &self.sad,
            Anim::Surprised => &self.surprised,
            Anim::Fidget => &self.fidget,
        };
        if wanted.frames.is_empty() { &self.idle } else { wanted }
    }

    /// Widest line of all frames (the pet is centered by this, so it does not wobble).
    pub fn width(&self) -> usize {
        [
            &self.idle,
            &self.dance,
            &self.sing,
            &self.sleep,
            &self.happy,
            &self.sad,
            &self.surprised,
            &self.fidget,
        ]
        .iter()
        .flat_map(|a| a.frames.iter())
        .flat_map(|frame| frame.iter())
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0)
        .min(MAX_WIDTH)
    }
}

/// Every pet. The first one is the default.
pub const ALL: &[&Species] = &[&kinds::cat::CAT, &kinds::bunny::BUNNY, &kinds::blob::BLOB];

/// The pet with this id (lowercase).
pub fn by_id(id: &str) -> Option<&'static Species> {
    ALL.iter().copied().find(|species| species.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::text::Span;

    const ALL_ANIMS: [Anim; 8] = [
        Anim::Idle,
        Anim::Dance,
        Anim::Sing,
        Anim::Sleep,
        Anim::Happy,
        Anim::Sad,
        Anim::Surprised,
        Anim::Fidget,
    ];

    /// Every pet's art fits the corner and draws the same in every terminal.
    #[test]
    fn every_pet_is_well_drawn() {
        let mut ids = Vec::new();
        for species in ALL {
            assert!(!species.idle.frames.is_empty(), "{}: idle is required", species.id);
            assert_eq!(species.id, species.id.to_lowercase());
            ids.push(species.id);
            for anim in ALL_ANIMS {
                let animation = species.animation(anim);
                assert!(animation.frame_ms >= 100, "{} {anim:?}: too fast", species.id);
                for frame in animation.frames {
                    for line in frame {
                        // Single-width characters only: chars = columns everywhere.
                        assert_eq!(
                            Span::raw(*line).width(),
                            line.chars().count(),
                            "{} {anim:?}: wide character in {line:?}",
                            species.id
                        );
                        assert!(
                            line.chars().count() <= MAX_WIDTH,
                            "{} {anim:?}: {line:?}",
                            species.id
                        );
                        assert!(!line.chars().any(char::is_control), "{}: {line:?}", species.id);
                    }
                }
            }
        }
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ALL.len(), "two pets share an id");
        assert_eq!(by_id("cat").map(|s| s.id), Some("cat"));
        assert!(by_id("dragon").is_none());
    }
}
