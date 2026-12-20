//! The blob: a jelly that squishes to the beat.

use crate::pet::species::{Animation, Frame, Species};

const SIT: Frame = [r#""#, r#"  .----."#, r#" ( o  o )"#, r#"  '----'"#];
const BLINK: Frame = [r#""#, r#"  .----."#, r#" ( -  - )"#, r#"  '----'"#];
const WOBBLE: Frame = [r#""#, r#"  .----."#, r#" ( o  o  )"#, r#"  '-----'"#];

pub const BLOB: Species = Species {
    id: "blob",
    idle: Animation {
        frames: &[SIT, SIT, SIT, BLINK, SIT, SIT, WOBBLE, SIT, SIT, SIT, BLINK, SIT],
        frame_ms: 400,
    },
    // Squash wide, stretch tall.
    dance: Animation {
        frames: &[
            [r#""#, r#""#, r#" .------. ♪"#, r#"(  ^  ^  )"#],
            [r#"   .--."#, r#"  ( ^^ )"#, r#"  (  w )"#, r#"   '--'"#],
            [r#""#, r#"♫ .----."#, r#"  ( ^  ^ )"#, r#"   '----'"#],
            [r#"   .--."#, r#"  ( ^^ ) ♪"#, r#"  ( w  )"#, r#"   '--'"#],
        ],
        frame_ms: 300,
    },
    sing: Animation {
        frames: &[
            [r#"        ♪"#, r#"  .----."#, r#" ( ^  ^ )"#, r#"  '-O--'"#],
            [r#"         ♫"#, r#"  .----."#, r#" ( -  - )"#, r#"  '-o--'"#],
        ],
        frame_ms: 450,
    },
    // Melts flat.
    sleep: Animation {
        frames: &[
            [r#""#, r#""#, r#" .------."#, r#"( -    - )"#],
            [r#""#, r#"        z"#, r#" .------."#, r#"( -    - )"#],
            [r#"         Z"#, r#"        z"#, r#" .------."#, r#"( -    - )"#],
        ],
        frame_ms: 700,
    },
    happy: Animation {
        frames: &[
            [r#"   ♥"#, r#"  .----."#, r#" ( ^  ^ )"#, r#"  '-ww-'"#],
            [r#"     ♥  ♥"#, r#"  .----."#, r#" ( >  < )"#, r#"  '-ww-'"#],
        ],
        frame_ms: 300,
    },
    sad: Animation {
        frames: &[
            [r#""#, r#"  .----."#, r#" ( ;  ; )"#, r#"  '----'"#],
            [r#""#, r#""#, r#" .------."#, r#"( ;    ; )"#],
        ],
        frame_ms: 700,
    },
    surprised: Animation {
        frames: &[
            [r#"   .--.  !"#, r#"  ( OO )"#, r#"  (  o )"#, r#"   '--'"#],
            [r#"   .--. !!"#, r#"  ( OO )"#, r#"  ( o  )"#, r#"   '--'"#],
        ],
        frame_ms: 250,
    },
    fidget: Animation {
        frames: &[
            [r#""#, r#"  .----."#, r#" (o  o  )"#, r#"  '----'"#],
            [r#""#, r#"  .----."#, r#" (o  o  )"#, r#"  '----'"#],
            SIT,
            [r#""#, r#"  .----."#, r#" (  o  o)"#, r#"  '----'"#],
            [r#""#, r#"  .----."#, r#" (  o  o)"#, r#"  '----'"#],
            SIT,
        ],
        frame_ms: 300,
    },
    idle_lines: &["*blorp*", "*wobbles*", "i am jelly.", "*squish*"],
};
