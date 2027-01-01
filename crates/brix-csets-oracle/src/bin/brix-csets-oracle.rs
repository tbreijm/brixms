//! `brix-csets-oracle`: reads ONE `brix.oracle.fixture@1` document on stdin and
//! writes ONE `brix.oracle.answer@1` document on stdout. Why a fixture is
//! refused, contradicted or malformed goes to stderr.
//!
//! Exit codes: 0 answered (completed, refused, contradicted, unfinished),
//! 2 unreadable or malformed fixture, 3 operation the oracle cannot compute
//! (a structured answer is still printed).

use std::io::{Read, Write};

fn main() {
    let mut input = Vec::new();
    if std::io::stdin()
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut input)
        .is_err()
        || input.len() > 16 * 1024 * 1024
    {
        eprintln!("brix-csets-oracle: cannot read the fixture (unreadable or larger than 16 MiB)");
        std::process::exit(2);
    }
    let (bytes, code, why) = brix_csets_oracle::fixture::answer_explained(&input);
    // The answer names the reason only by its digest.
    if let Some(why) = why {
        eprintln!("brix-csets-oracle: {why}");
    }
    let mut out = std::io::stdout();
    if out
        .write_all(&bytes)
        .and_then(|()| out.write_all(b"\n"))
        .is_err()
    {
        std::process::exit(2);
    }
    std::process::exit(code);
}
