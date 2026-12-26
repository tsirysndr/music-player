//! Prints the tag key and the detected key for audio files, one line each:
//! `<detected>\t<tag or ->\t<seconds>\t<path>`. For checking the detector
//! against another tool over a folder of real music.
//!
//!   cargo run --release -p music-player-analysis --example keycheck -- a.m4a b.mp3

use std::path::Path;

fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("usage: keycheck <audio files...>");
        std::process::exit(2);
    }
    for path in paths {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(cause) => {
                println!("ERROR\t-\t0\t{path}\t{cause}");
                continue;
            }
        };
        let hint = Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_owned);
        match music_player_analysis::decode(&bytes, hint.as_deref()) {
            Ok(decoded) => {
                let detected = decoded
                    .detected_key
                    .map(|(k, score)| format!("{}:{score:.3}", k.name()))
                    .unwrap_or_else(|| "SILENCE".into());
                let tag = decoded.tags.key.unwrap_or_else(|| "-".into());
                println!("{detected}\t{tag}\t{:.1}\t{path}", decoded.duration);
            }
            Err(cause) => println!("ERROR\t-\t0\t{path}\t{cause}"),
        }
    }
}
