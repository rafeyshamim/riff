//! The cat. Frames are 4 lines; raw strings keep `\` and `"` readable.

use crate::pet::species::{Animation, Frame, Species};

const SIT: Frame = [r#" /\_/\"#, r#"( o.o )"#, r#" > ^ <"#, r#"(")_(")~"#];
const BLINK: Frame = [r#" /\_/\"#, r#"( -.- )"#, r#" > ^ <"#, r#"(")_(")~"#];
const TAIL_UP: Frame = [r#" /\_/\"#, r#"( o.o )"#, r#" > ^ <"#, r#"(")_(")_/"#];
const TAIL_HIGH: Frame = [r#" /\_/\"#, r#"( o.o )  /"#, r#" > ^ <  /"#, r#"(")_(")/"#];

pub const CAT: Species = Species {
    id: "cat",
    // Mostly still, with a blink and a tail flick: calm, never frozen.
    idle: Animation {
        frames: &[
            SIT, SIT, SIT, SIT, SIT, BLINK, SIT, SIT, SIT, TAIL_UP, TAIL_HIGH, TAIL_UP, SIT, SIT,
            SIT, SIT, BLINK, SIT, BLINK, SIT,
        ],
        frame_ms: 350,
    },
    // Head bob from side to side, paws up, notes flying.
    dance: Animation {
        frames: &[
            [r#" /\_/\  ♪"#, r#"( ^.^ )"#, r#"/(   )\"#, r#"(") (")"#],
            [r#"  /\_/\"#, r#" ( ^o^ ) ♫"#, r#"  \( )/"#, r#"  (")(")"#],
            [r#"♪ /\_/\"#, r#"  ( ^.^ )"#, r#"  /(   )\"#, r#"  (") (")"#],
            [r#"  /\_/\"#, r#"♫( ^-^ )"#, r#"  \( )/"#, r#"  (")(")"#],
        ],
        frame_ms: 300,
    },
    // Mouth open (the `^` nose becomes `O`), eyes closed on long notes.
    sing: Animation {
        frames: &[
            [r#" /\_/\  ♪"#, r#"( o.o )"#, r#" > O <"#, r#"(")_(")~"#],
            [r#" /\_/\   ♫"#, r#"( -.- )"#, r#" > o <"#, r#"(")_(")~"#],
            [r#" /\_/\ ♪"#, r#"( ^.^ )"#, r#" > O <"#, r#"(")_(")_/"#],
            [r#" /\_/\  ♫ ♪"#, r#"( -.- )"#, r#" > o <"#, r#"(")_(")~"#],
        ],
        frame_ms: 450,
    },
    // Curled up, the z's rise.
    sleep: Animation {
        frames: &[
            [r#""#, r#" /\_/\"#, r#"( -.- )"#, r#"(")_(")~"#],
            [r#"        z"#, r#" /\_/\"#, r#"( -.- )"#, r#"(")_(")~"#],
            [r#"         Z"#, r#" /\_/\  z"#, r#"( -.- )"#, r#"(")_(")~"#],
            [r#"        z"#, r#" /\_/\   Z"#, r#"( -.- ) z"#, r#"(")_(")~"#],
        ],
        frame_ms: 700,
    },
    happy: Animation {
        frames: &[
            [r#" /\_/\  ♥"#, r#"( ^w^ )"#, r#" > ^ <"#, r#"(")_(")~"#],
            [r#" /\_/\ ♥  ♥"#, r#"( ^w^ )"#, r#" > ^ <"#, r#"(")_(")_/"#],
            [r#"♥/\_/\   ♥"#, r#"( >w< )"#, r#" > ^ <"#, r#"(")_(")~"#],
            [r#" /\_/\  ♥"#, r#"( ^w^ ) ♥"#, r#" > ^ <"#, r#"(")_(")_/"#],
        ],
        frame_ms: 300,
    },
    sad: Animation {
        frames: &[
            [r#" /\_/\"#, r#"( ;_; )"#, r#" > ^ <"#, r#"(")_(")"#],
            [r#" /\_/\"#, r#"( T_T )"#, r#" > ^ <"#, r#"(")_(")"#],
        ],
        frame_ms: 600,
    },
    surprised: Animation {
        frames: &[
            [r#" /\_/\  !"#, r#"( O.O )"#, r#" > o <"#, r#"(")_(")~"#],
            [r#" /\_/\ !!"#, r#"( O_O )"#, r#" > o <"#, r#"(")_(")/"#],
        ],
        frame_ms: 250,
    },
    // Looks left, looks right, an ear twitches.
    fidget: Animation {
        frames: &[
            [r#" /\_/\"#, r#"(o.o  )"#, r#" > ^ <"#, r#"(")_(")~"#],
            [r#" /\_/\"#, r#"(o.o  )"#, r#" > ^ <"#, r#"(")_(")~"#],
            SIT,
            [r#" /\_/\"#, r#"(  o.o)"#, r#" > ^ <"#, r#"(")_(")~"#],
            [r#" /\_/\"#, r#"(  o.o)"#, r#" > ^ <"#, r#"(")_(")~"#],
            SIT,
            [r#" /\_/|"#, r#"( o.o )"#, r#" > ^ <"#, r#"(")_(")~"#],
            SIT,
            [r#" |\_/\"#, r#"( o.o )"#, r#" > ^ <"#, r#"(")_(")~"#],
            SIT,
        ],
        frame_ms: 300,
    },
    idle_lines: &["mrrp.", "*purrs*", "*licks paw*", "meow?", "*stares at a wall*"],
};
