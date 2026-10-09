//! Bounded private player-key input. No key bytes are logged.
pub fn read_players(path: std::ffi::OsString) -> std::io::Result<Vec<dvd_p4_css::Key>> {
    use std::io::{self, Read};
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(65_537)
        .read_to_string(&mut text)?;
    if text.len() > 65_536 {
        return Err(io::Error::other("player-key file is too large"));
    }
    let mut keys = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let digits: String = line.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        keys.push(
            dvd_p4_css::parse_key(&digits)
                .map_err(|_| io::Error::other("invalid player-key file"))?,
        );
        if keys.len() > 512 {
            return Err(io::Error::other("too many player keys"));
        }
    }
    if keys.is_empty() {
        return Err(io::Error::other("player-key file is empty"));
    }
    Ok(keys)
}
