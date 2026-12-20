//! The bunny. It hops: the body moves one line up and back down.

use crate::pet::species::{Animation, Frame, Species};

const SIT: Frame = [r#""#, r#"  (\ /)"#, r#"  ( o.o)"#, r#"  c(")(")"#];
const BLINK: Frame = [r#""#, r#"  (\ /)"#, r#"  ( -.-)"#, r#"  c(")(")"#];
const EAR_FLOP: Frame = [r#""#, r#"  (\ \_"#, r#"  ( o.o)"#, r#"  c(")(")"#];

pub const BUNNY: Species = Species {
    id: "bunny",
    idle: Animation {
        frames: &[
            SIT, SIT, SIT, SIT, BLINK, SIT, SIT, SIT, EAR_FLOP, EAR_FLOP, SIT, SIT, SIT, BLINK,
            SIT, SIT,
        ],
        frame_ms: 350,
    },
    // Hop, hop, to the side and back.
    dance: Animation {
        frames: &[
            [r#"  (\ /)"#, r#"  ( ^.^) ♪"#, r#"  c(")(")"#, r#""#],
            [r#""#, r#"   (\ /)"#, r#"   ( ^o^)"#, r#"   c(")(")"#],
            [r#"♫   (\ /)"#, r#"    ( ^.^)"#, r#"    c(")(")"#, r#""#],
            [r#""#, r#"   (\ /)"#, r#"   ( ^-^)"#, r#"   c(")(")"#],
        ],
        frame_ms: 300,
    },
    sing: Animation {
        frames: &[
            [r#"        ♪"#, r#"  (\ /)"#, r#"  ( ^o^)"#, r#"  c(")(")"#],
            [r#"         ♫"#, r#"  (\ /)"#, r#"  ( -o-)"#, r#"  c(")(")"#],
            [r#"       ♪ ♫"#, r#"  (\ /)"#, r#"  ( ^O^)"#, r#"  c(")(")"#],
        ],
        frame_ms: 450,
    },
    // Ears down, curled up.
    sleep: Animation {
        frames: &[
            [r#""#, r#"  (_ _)"#, r#"  ( -.-)"#, r#"  c(")(")"#],
            [r#"        z"#, r#"  (_ _)"#, r#"  ( -.-)"#, r#"  c(")(")"#],
            [r#"         Z"#, r#"  (_ _)  z"#, r#"  ( -.-)"#, r#"  c(")(")"#],
        ],
        frame_ms: 700,
    },
    happy: Animation {
        frames: &[
            [r#"  (\ /) ♥"#, r#"  ( ^.^)"#, r#"  c(")(")"#, r#""#],
            [r#"      ♥ ♥"#, r#"  (\ /)"#, r#"  ( ^w^)"#, r#"  c(")(")"#],
            [r#"♥ (\ /)  ♥"#, r#"  ( >w<)"#, r#"  c(")(")"#, r#""#],
            [r#"        ♥"#, r#"  (\ /)"#, r#"  ( ^w^)"#, r#"  c(")(")"#],
        ],
        frame_ms: 300,
    },
    sad: Animation {
        frames: &[
            [r#""#, r#"  (_ _)"#, r#"  ( ;.;)"#, r#"  c(")(")"#],
            [r#""#, r#"  (_ _)"#, r#"  ( T.T)"#, r#"  c(")(")"#],
        ],
        frame_ms: 600,
    },
    surprised: Animation {
        frames: &[
            [r#"  (| |)  !"#, r#"  ( O.O)"#, r#"  c(")(")"#, r#""#],
            [r#""#, r#"  (| |) !!"#, r#"  ( O_O)"#, r#"  c(")(")"#],
        ],
        frame_ms: 250,
    },
    // Nose twitch and a look around.
    fidget: Animation {
        frames: &[
            [r#""#, r#"  (\ /)"#, r#"  (o.o )"#, r#"  c(")(")"#],
            [r#""#, r#"  (\ /)"#, r#"  (o.o )"#, r#"  c(")(")"#],
            SIT,
            [r#""#, r#"  (\ /)"#, r#"  ( o,o)"#, r#"  c(")(")"#],
            SIT,
            [r#""#, r#"  (\ /)"#, r#"  ( o,o)"#, r#"  c(")(")"#],
            SIT,
        ],
        frame_ms: 300,
    },
    idle_lines: &["*nose wiggle*", "*thump thump*", "got carrots?", "*hops in place*"],
};
