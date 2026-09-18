//! Decode an AC-3 elementary stream to native-channel interleaved f32le PCM.
use dvd_p4_ac3::{Decoder, MAX_CHANNELS, SAMPLES_PER_FRAME, Workspace};
use std::{
    env,
    error::Error,
    fs,
    io::{BufWriter, Write},
};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err(
            "usage: decode-ac3 INPUT.ac3 OUTPUT.f32 (native AC-3 channel order, f32le)".into(),
        );
    }
    if args[0] == args[1] {
        return Err("input and output paths must differ".into());
    }
    let input = fs::read(&args[0])?;
    if input.is_empty() {
        return Err("empty AC-3 input".into());
    }
    // Create a new file to avoid replacing an input alias or existing output.
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&args[1])?;
    let mut output = BufWriter::new(file);
    let mut decoder = Box::new(Decoder::new());
    let mut work = Box::new(Workspace::default());
    let mut pcm = vec![0.0; MAX_CHANNELS * SAMPLES_PER_FRAME];
    let mut offset = 0;
    let mut frames = 0;
    while offset < input.len() {
        let info = decoder
            .decode_frame(&input[offset..], &mut pcm, &mut work)
            .map_err(|error| format!("AC-3 at byte {offset}: {error:?}"))?;
        if frames == 0 {
            eprintln!(
                "{} Hz, {} channels, acmod={}, lfe={}; native channel order, f32le",
                info.format.sample_rate_hz,
                info.format.channels(),
                info.format.audio_coding_mode,
                info.format.lfe
            );
        }
        for sample in &pcm[..info.samples_written] {
            output.write_all(&sample.to_le_bytes())?;
        }
        offset += info.bytes_consumed;
        frames += 1;
    }
    output.flush()?;
    eprintln!(
        "decoded {frames} frames, {} samples/channel",
        frames * SAMPLES_PER_FRAME
    );
    Ok(())
}
