use std::io::{self, Read};

pub(crate) fn read_retrying_interrupted(
    input: &mut impl Read,
    dst: &mut [u8],
) -> io::Result<usize> {
    loop {
        match input.read(dst) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}
