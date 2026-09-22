//! Decode an MPEG-1 Layer II elementary stream to interleaved f32le PCM.
use dvd_p4_mp2::{
    Decoder, FrameHeader, HEADER_LEN, MAX_CHANNELS, MAX_FRAME_LEN, SAMPLES_PER_FRAME, Workspace,
};
use std::{
    env,
    error::Error,
    fs,
    io::{BufReader, BufWriter, Read, Write},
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
        return Err("usage: decode-mp2 INPUT.mp2 OUTPUT.f32 (mono or left/right, f32le)".into());
    }
    let mut input = BufReader::new(fs::File::open(&args[0])?);
    let mut bytes = [0; MAX_FRAME_LEN];
    // Read the first prefix before creating output. create_new also prevents
    // overwriting input aliases and existing output files.
    input.read_exact(&mut bytes[..HEADER_LEN])?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&args[1])?;
    let mut output = BufWriter::new(file);
    let mut decoder = Box::new(Decoder::new());
    let mut work = Box::new(Workspace::default());
    let mut pcm = [0.0; MAX_CHANNELS * SAMPLES_PER_FRAME];
    let mut offset = 0_u64;
    let mut frames = 0_u64;
    loop {
        let header = FrameHeader::parse(&bytes[..HEADER_LEN])
            .map_err(|error| format!("MP2 at byte {offset}: {error:?}"))?;
        input
            .read_exact(&mut bytes[HEADER_LEN..header.frame_len])
            .map_err(|error| format!("MP2 at byte {offset}: incomplete frame: {error}"))?;
        let info = decoder
            .decode_frame(&bytes[..header.frame_len], &mut pcm, &mut work)
            .map_err(|error| format!("MP2 at byte {offset}: {error:?}"))?;
        if frames == 0 {
            eprintln!(
                "{} Hz, {} channels, {:?}; interleaved f32le",
                header.sample_rate_hz,
                header.mode.channels(),
                header.mode
            );
        }
        for sample in &pcm[..info.samples_written] {
            output.write_all(&sample.to_le_bytes())?;
        }
        frames += 1;
        offset += info.bytes_consumed as u64;
        // Distinguish clean EOF from a partial next header.
        if input.read(&mut bytes[..1])? == 0 {
            break;
        }
        input
            .read_exact(&mut bytes[1..HEADER_LEN])
            .map_err(|error| format!("MP2 at byte {offset}: incomplete header: {error}"))?;
    }
    output.flush()?;
    eprintln!(
        "decoded {frames} frames, {} samples/channel",
        frames * SAMPLES_PER_FRAME as u64
    );
    Ok(())
}
