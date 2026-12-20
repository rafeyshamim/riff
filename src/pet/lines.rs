//! What pets say. `{name}`, `{song}` and `{artist}` are filled in.
//! Keep lines short: the bubble is small (they wrap after ~20 columns).

/// Why the pet talks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topic {
    Hello,
    NewSong,
    Paused,
    Sleepy,
    Liked,
    Skipped,
    Loud,
    Muted,
    LateNight,
    Error,
    Petted,
    Singing,
    Idle,
}

pub fn lines(topic: Topic) -> &'static [&'static str] {
    match topic {
        Topic::Hello => {
            &["hi! i'm {name}", "{name} reporting for vibes", "music time?", "oh hey, you're back!"]
        }
        Topic::NewSong => &[
            "ooh, {song}!",
            "{artist}? nice pick",
            "this one slaps",
            "♪ {song} ♪",
            "turn it up!",
            "i know this one!",
        ],
        Topic::Paused => &["paused? ok…", "taking a break?", "i'll wait here", "silence… hmm"],
        Topic::Sleepy => &["zzz…", "wake me for the next song", "*snores softly*"],
        Topic::Liked => &["good taste ♥", "added to the heart pile!", "yesss ♥", "a classic now"],
        Topic::Skipped => &["not this one?", "next!", "too picky…", "skip skip skip"],
        Topic::Loud => &["too loud!", "my ears!!", "BIG SOUND"],
        Topic::Muted => &["shh…", "where did the music go?"],
        Topic::LateNight => &["it's late…", "one more song, then sleep?", "night owl mode"],
        Topic::Error => &["uh oh…", "something broke :(", "the music is lost?"],
        Topic::Petted => &["hehe ♥", "more pets pls", "*happy noises*", "♥ ♥ ♥", "you're the best"],
        Topic::Singing => &["la la la ♪", "♪ singing along ♪", "i know the words!"],
        Topic::Idle => &["hmm…", "play something?", "*looks around*", "i'm bored", "what's next?"],
    }
}

/// Fills in the placeholders; long song names are cut so the bubble stays small.
pub fn fill(line: &str, name: &str, song: &str, artist: &str) -> String {
    line.replace("{name}", name)
        .replace("{song}", &cut(song, 22))
        .replace("{artist}", &cut(artist, 18))
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_and_cuts() {
        assert_eq!(fill("hi! i'm {name}", "Koki", "", ""), "hi! i'm Koki");
        let line = fill("ooh, {song}!", "", "A Very Long Song Name That Never Ends", "");
        assert_eq!(line, "ooh, A Very Long Song Name…!");
        for topic in [Topic::Hello, Topic::NewSong, Topic::Idle, Topic::Petted] {
            assert!(!lines(topic).is_empty());
        }
    }
}
