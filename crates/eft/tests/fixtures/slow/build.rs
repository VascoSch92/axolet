//! Takes minutes, and shows that it runs: `beats` in its directory grows.

use std::io::Write;

fn main() {
    let beats = std::env::var("OUT_DIR").unwrap() + "/beats";
    let mut beats = std::fs::File::create(beats).unwrap();
    for _ in 0..10_000 {
        beats.write_all(b"beat\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
