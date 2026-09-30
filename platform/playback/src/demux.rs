//! Shared DVD Program Stream packet routing. Sources: `docs/DVD_NAVIGATION.md`.

/// A DVD private-stream-1 payload after the PES header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrivateStream1Kind {
    Subpicture,
    Other,
}

/// Identifies the physical DVD subpicture substream.
#[must_use]
pub fn private_stream_1_kind(payload: &[u8]) -> PrivateStream1Kind {
    if payload.first().is_some_and(|id| (0x20..=0x3f).contains(id)) {
        PrivateStream1Kind::Subpicture
    } else {
        PrivateStream1Kind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subpicture_ids_do_not_enter_audio_routes() {
        for id in 0x20..=0x3f {
            assert_eq!(private_stream_1_kind(&[id]), PrivateStream1Kind::Subpicture);
        }
        for payload in [&[][..], &[0x1f][..], &[0x80][..], &[0xa0][..]] {
            assert_eq!(private_stream_1_kind(payload), PrivateStream1Kind::Other);
        }
    }
}
