//! `nostromo-visual-encode`: the bounded decode/re-encode step of agent
//! visuals. Reads a picture on stdin, writes `width u32 LE, height u32 LE,
//! media byte, bytes` on stdout; a refusal is its exit code and nothing else.
//! Started only by `nostromd` (`src/visuals/encode.rs`).

fn main() {
    std::process::exit(nostromo::visuals::encode::child_main());
}
