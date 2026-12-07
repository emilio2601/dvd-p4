use std::{
    env,
    error::Error,
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::Path,
    time::Instant,
};

mod dvd_audio;
mod dvd_audit;
mod dvd_captions;
mod dvd_decode;
mod dvd_metadata;
mod dvd_navigation;
mod dvd_null;
mod dvd_overlay;
mod dvd_play;
mod dvd_probe;
mod dvd_seek;
mod dvd_source;
mod io_retry;
#[cfg(target_os = "linux")]
mod kiosk;
mod ps_probe;
mod scsi_probe;

use io_retry::read_retrying_interrupted;

use dvd_p4_host::{
    DEFAULT_CHUNK_BYTES, PlaneMetrics, benchmark_m2v, compare_m2v, decode_m2v, drive::DriveSpec,
    link::LinkSpec, write_visible_frame,
};
use dvd_p4_mpeg2::{
    AspectRatio, ChromaFormat, DecodeError, DecodeLimits, FrameRate, HeaderTraceEvent,
    Mpeg2HeaderParser, PictureCodingType, PictureStructure, StreamPosition,
};

fn main() {
    let diagnostics = dvd_p4_host::diagnostics::start().expect("start diagnostic writer");
    if let Err(error) = run() {
        dvd_p4_host::diagnostics::log(format_args!("error: {error}"));
        drop(diagnostics);
        #[cfg(target_os = "linux")]
        if env::var_os("DVDP4_KIOSK_CHILD").is_some() {
            std::process::exit(kiosk::playback_exit_code(&error.to_string()));
        }
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os();
    let program = args.next().unwrap_or_default();
    let command = args.next();
    match command.as_deref().and_then(|value| value.to_str()) {
        #[cfg(target_os = "linux")]
        Some("kiosk") => kiosk::run(&mut args),
        Some("m2v") => run_m2v(&mut args),
        Some("audit-dvd") => dvd_audit::run(&mut args),
        Some("probe") => run_probe(&mut args),
        Some("decode-dvd") => {
            dvd_decode::arguments(&mut args).and_then(|options| dvd_decode::run(&options))
        }
        Some("inspect-dvd") => {
            exactly_one_path(&mut args).and_then(|image| dvd_probe::inspect(Path::new(&image)))
        }
        Some("inspect-ps") => {
            exactly_one_path(&mut args).and_then(|input| ps_probe::inspect(Path::new(&input)))
        }
        Some("serve") => exactly_two_paths(&mut args)
            .and_then(|(link, drive)| serve(&LinkSpec::parse(&link)?, &DriveSpec::parse(&drive)?)),
        Some("play") => play_arguments(&mut args).and_then(|(options, link, null, seconds)| {
            if null {
                return dvd_null::run(&options, seconds);
            }
            if let Some(link) = link {
                let start = dvd_p4_player_core::presentation::PlaybackStart {
                    selection: dvd_p4_player_core::presentation::ChapterSelection {
                        title: options.title,
                        chapter: options.chapter,
                    },
                    audio: dvd_p4_player_core::presentation::AudioSelection {
                        track: options.audio,
                    },
                };
                play_p4(
                    &link,
                    &options.source,
                    start,
                    options.first_play,
                    options.output,
                )
            } else {
                dvd_play::run(&options)
            }
        }),
        _ => {
            print_usage(Path::new(&program));
            Err("invalid arguments".into())
        }
    }
}

fn run_m2v(args: &mut impl Iterator<Item = std::ffi::OsString>) -> Result<(), Box<dyn Error>> {
    match args.next().as_deref().and_then(|value| value.to_str()) {
        Some("inspect") => exactly_one_path(args).and_then(|input| inspect_m2v(Path::new(&input))),
        Some("decode") => exactly_two_paths(args)
            .and_then(|(input, output)| decode_to_raw(Path::new(&input), Path::new(&output))),
        Some("compare") => exactly_two_paths(args).and_then(|(input, reference)| {
            compare_to_raw(Path::new(&input), Path::new(&reference))
        }),
        Some("benchmark") => benchmark_arguments(args)
            .and_then(|(input, iterations)| benchmark_path(Path::new(&input), iterations)),
        _ => Err("m2v needs inspect, decode, compare, or benchmark".into()),
    }
}

fn run_probe(args: &mut impl Iterator<Item = std::ffi::OsString>) -> Result<(), Box<dyn Error>> {
    match args.next().as_deref().and_then(|value| value.to_str()) {
        Some("audio") => no_more_arguments(args).and_then(|()| probe_audio()),
        Some("video") => no_more_arguments(args).and_then(|()| probe_video()),
        Some("link") => {
            exactly_one_path(args).and_then(|link| probe_link(&LinkSpec::parse(&link)?))
        }
        Some("throughput") => {
            exactly_one_path(args).and_then(|link| probe_link_throughput(&LinkSpec::parse(&link)?))
        }
        Some("drive") => exactly_one_path(args)
            .and_then(|drive| scsi_probe::probe_drive(&DriveSpec::parse(&drive)?)),
        _ => Err("probe needs audio, video, link, throughput, or drive".into()),
    }
}

fn no_more_arguments(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
) -> Result<(), Box<dyn Error>> {
    if args.next().is_some() {
        return Err("command accepts no arguments".into());
    }
    Ok(())
}

fn exactly_one_path(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
) -> Result<std::ffi::OsString, Box<dyn Error>> {
    let path = args.next().ok_or("missing path")?;
    if args.next().is_some() {
        return Err("command accepts exactly one path".into());
    }
    Ok(path)
}

fn exactly_two_paths(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
) -> Result<(std::ffi::OsString, std::ffi::OsString), Box<dyn Error>> {
    let first = args.next().ok_or("missing input path")?;
    let second = args.next().ok_or("missing output or reference path")?;
    if args.next().is_some() {
        return Err("command accepts exactly two paths".into());
    }
    Ok((first, second))
}

/// Follow the disc's first-play path unless a title or chapter is selected.
type PlaySelection = (dvd_decode::Options, Option<LinkSpec>, bool, Option<u32>);

fn play_arguments(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
) -> Result<PlaySelection, Box<dyn Error>> {
    let mut args = args.peekable();
    let source = if args
        .peek()
        .is_some_and(|argument| !argument.to_string_lossy().starts_with("--"))
    {
        DriveSpec::parse(&args.next().expect("source is present"))?
    } else {
        DriveSpec::Auto
    };
    let mut link = None;
    let mut null = false;
    let mut null_seconds = None;
    let mut selection = Vec::new();
    while let Some(argument) = args.next() {
        if argument == "--p4" {
            if link.is_some() {
                return Err("duplicate --p4 option".into());
            }
            link = Some(LinkSpec::parse(&args.next().ok_or("--p4 needs a link")?)?);
        } else if argument == "--null" {
            if null {
                return Err("duplicate --null option".into());
            }
            null = true;
        } else if argument == "--null-seconds" {
            if null_seconds.is_some() {
                return Err("duplicate --null-seconds option".into());
            }
            let value = args.next().ok_or("--null-seconds needs a number")?;
            let seconds = value
                .to_str()
                .ok_or("--null-seconds is not UTF-8")?
                .parse::<u32>()?;
            if !(1..=28_800).contains(&seconds) {
                return Err("--null-seconds must be in 1..=28800".into());
            }
            null_seconds = Some(seconds);
        } else {
            selection.push(argument);
        }
    }
    let direct_selection = selection.iter().any(|argument| {
        matches!(
            argument.to_str(),
            Some("--title" | "--chapter" | "--end-chapter")
        )
    });
    let mut options = dvd_decode::arguments_for_source(source, &mut selection.into_iter())?;
    if !direct_selection {
        options.first_play = true;
    }
    if link.is_some() && options.end_chapter.is_some() {
        return Err("--end-chapter needs host decoding".into());
    }
    if null && link.is_some() {
        return Err("--null cannot be combined with --p4".into());
    }
    if null && options.end_chapter.is_some() {
        return Err("--null does not support --end-chapter".into());
    }
    if null && options.output != dvd_p4_host::audio::OutputPreference::Auto {
        return Err("--null does not support audio output options".into());
    }
    if !null && null_seconds.is_some() {
        return Err("--null-seconds requires --null".into());
    }
    Ok((options, link, null, null_seconds))
}

fn benchmark_arguments(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
) -> Result<(std::ffi::OsString, u32), Box<dyn Error>> {
    let path = args.next().ok_or("missing input path")?;
    let iterations = match args.next() {
        Some(value) => value
            .to_str()
            .ok_or("iterations must be UTF-8")?
            .parse::<u32>()?,
        None => 3,
    };
    if args.next().is_some() {
        return Err("m2v benchmark accepts a path and optional iteration count".into());
    }
    Ok((path, iterations))
}

fn print_usage(program: &Path) {
    let program = program.file_name().unwrap_or_default().to_string_lossy();
    eprintln!(
        "usage:\n  {program} kiosk [/dev/sr0] (Linux, host decoding)\n  {program} audit-dvd SOURCE --report PATH [--resume] [--metadata-only] [--max-sectors N] [--decode-frames N] [--decode-budget N] [--seek-probes]\n  {program} play [SOURCE] [--p4 LINK | --null [--null-seconds N]] [--first-play] [--title N] [--chapter N] [--end-chapter N] [--audio N] [--stereo | --speaker-map FL,FR,FC,LFE,SL,SR]\n  {program} inspect-dvd IMAGE.iso\n  {program} decode-dvd IMAGE.iso [--title N] [--chapter N] [--end-chapter N] [--audio N]\n  {program} inspect-ps INPUT.mpg\n  {program} serve LINK DRIVE\n  {program} m2v {{inspect|decode|compare|benchmark}} ...\n  {program} probe {{audio|video|link|throughput|drive}} ...\n\nWithout SOURCE, play selects one optical /dev/diskN drive on macOS or one /dev/srN drive on Linux. Playback checks that it is an optical drive. SOURCE can be an ISO path, iso:PATH, a Linux SCSI node (/dev/bsg/*, /dev/sg*, /dev/sr*), or a macOS optical drive (/dev/diskN). Without --p4, decoding runs on the host.\nplay follows the disc's first-play commands by default. --title, --chapter, or --end-chapter selects direct title playback. --first-play explicitly requests disc startup.\n--null decodes one navigation route without audio or video devices. Select a title and chapter to test title content. --null-seconds N stops after N seconds of video and reports decode headroom. --null cannot use --p4, --end-chapter, or speaker options.\n--p4 selects P4 decoding and needs a CDC ACM tty path or usb[:VVVV:PPPP[:SERIAL]] link (default 303a:4001). --end-chapter needs host decoding. --speaker-map enables 5.1 when the device supports it; --stereo selects stereo.\n--first-play cannot be combined with title or chapter selection."
    );
}

fn probe_video() -> Result<(), Box<dyn Error>> {
    dvd_p4_host::video::run_video_probe(std::time::Duration::from_secs(2))?;
    Ok(())
}

fn probe_audio() -> Result<(), Box<dyn Error>> {
    use std::{thread, time::Duration};

    use dvd_p4_companion_protocol::{AudioConfig, AudioData, SampleFormat};
    use dvd_p4_host::audio::{AudioSink, CpalAudioSink};

    let sink = CpalAudioSink::open_default(
        AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        },
        24_000,
    )?;
    let silence = vec![0_u8; 24_000 * 4];
    sink.enqueue(AudioData {
        epoch: 1,
        pts_90khz: 0,
        first_sample: 0,
        frames: 24_000,
        samples_le: &silence,
    })?;
    thread::sleep(Duration::from_millis(250));
    let clock = sink.clock();
    let released_frames = sink.take_released_frames();
    println!(
        "device={:?} sample_rate={} rendered_frames={} queued_frames={} released_frames={} underruns={} monotonic_ns={}",
        sink.device_description(),
        clock.sample_rate,
        clock.rendered_frames,
        clock.queued_frames,
        released_frames,
        clock.underruns,
        clock.monotonic_ns
    );
    Ok(())
}

fn probe_link(spec: &LinkSpec) -> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    use dvd_p4_companion_protocol::{
        Capabilities, DecodeStatus, FrameDecoder, FrameKind, MAGIC, MAX_FRAME_PAYLOAD,
    };
    use dvd_p4_host::link::Link;

    let mut link = Link::open(spec, Duration::from_secs(10), Duration::from_secs(10))?;
    println!("link={}", link.description());
    let mut scratch = vec![0_u8; MAX_FRAME_PAYLOAD as usize];
    let mut decoder = FrameDecoder::new(&mut scratch);
    let mut chunk = vec![0_u8; 64 * 1_024];
    let mut total_bytes = 0_usize;
    let mut stale_bytes = 0_usize;
    loop {
        let count = read_retrying_interrupted(&mut link, &mut chunk)?;
        if count == 0 {
            return Err("link closed before the P4 sent HELLO".into());
        }
        total_bytes += count;
        let mut offset = 0;
        while offset < count {
            let start = offset;
            let progress = decoder.push(&chunk[offset..count]);
            offset += progress.consumed;
            match progress.status {
                DecodeStatus::NeedInput => {}
                DecodeStatus::Error(_) => {
                    // The tail of an abandoned session may precede the HELLO;
                    // realign on the next magic like the session preamble scan.
                    decoder.reset();
                    let resume = chunk[start + 1..count]
                        .windows(MAGIC.len())
                        .position(|window| window == MAGIC)
                        .map_or(count, |found| start + 1 + found);
                    stale_bytes += resume - start;
                    offset = resume;
                }
                DecodeStatus::Frame(frame) => {
                    println!(
                        "frame kind={:?} id={} flags={:#06x} payload_len={} after_bytes={total_bytes} stale_bytes={stale_bytes}",
                        frame.header.kind,
                        frame.header.id,
                        frame.header.flags,
                        frame.header.payload_len
                    );
                    if frame.header.kind == FrameKind::Hello {
                        let capabilities = Capabilities::decode(frame.payload)
                            .map_err(|error| format!("invalid HELLO capabilities: {error:?}"))?;
                        println!("hello capabilities={capabilities:?}");
                        return Ok(());
                    }
                }
            }
        }
    }
}

fn probe_link_throughput(spec: &LinkSpec) -> Result<(), Box<dyn Error>> {
    use std::{io::Read, time::Duration};

    use dvd_p4_host::link::Link;

    const EXPECTED_BYTES: u32 = 64 * 1024 * 1024;
    const EXPECTED_PATTERN: u8 = 0xa5;

    let mut link = Link::open(spec, Duration::from_secs(10), Duration::from_secs(10))?;
    println!("link={}", link.description());
    link.write_all(b"DVDP4-TX/1\n")?;
    link.flush()?;
    let ready = read_link_line(&mut link)?;
    if ready != format!("DVDP4-TX-READY/1 bytes={EXPECTED_BYTES}") {
        return Err(format!("unexpected throughput response: {ready}").into());
    }

    let started = Instant::now();
    let mut remaining = usize::try_from(EXPECTED_BYTES)?;
    let mut buffer = vec![0_u8; 256 * 1024];
    while remaining != 0 {
        let request = remaining.min(buffer.len());
        link.read_exact(&mut buffer[..request])?;
        if buffer[..request]
            .iter()
            .any(|&byte| byte != EXPECTED_PATTERN)
        {
            return Err("throughput payload pattern mismatch".into());
        }
        remaining -= request;
    }
    let elapsed = started.elapsed();
    let result = read_link_line(&mut link)?;
    if !result.starts_with("DVDP4-TX-OK/1 ") {
        return Err(format!("unexpected throughput result: {result}").into());
    }
    let mib_per_second = f64::from(EXPECTED_BYTES) / elapsed.as_secs_f64() / (1024.0 * 1024.0);
    println!(
        "host_receive bytes={EXPECTED_BYTES} elapsed_us={} mib_s={mib_per_second:.3}",
        elapsed.as_micros()
    );
    println!("{result}");
    Ok(())
}

fn read_link_line(link: &mut dvd_p4_host::link::Link) -> Result<String, Box<dyn Error>> {
    use std::io::Read;

    let mut response = Vec::with_capacity(128);
    let mut byte = [0_u8; 1];
    loop {
        link.read_exact(&mut byte)?;
        match byte[0] {
            b'\n' => return Ok(String::from_utf8(response)?),
            b'\r' => {}
            _ if response.len() < 512 => response.push(byte[0]),
            _ => return Err("link response line exceeds 512 bytes".into()),
        }
    }
}

fn serve(link_spec: &LinkSpec, drive_spec: &DriveSpec) -> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    use dvd_p4_host::link::Link;

    let mut link = Link::open(link_spec, Duration::from_secs(130), Duration::from_secs(10))?;
    let mut drive = drive_spec.open()?;
    eprintln!(
        "serving M0 link={} drive={}",
        link.description(),
        drive.description()
    );
    let ended = dvd_p4_host::companion::serve_m0(&mut link, &mut drive)?;
    eprintln!("M0 session ended: {ended:?}");
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn play_p4(
    link_spec: &LinkSpec,
    drive_spec: &DriveSpec,
    start: dvd_p4_player_core::presentation::PlaybackStart,
    first_play: bool,
    output: dvd_p4_host::audio::OutputPreference,
) -> Result<(), Box<dyn Error>> {
    use std::{sync::mpsc, thread};

    use dvd_p4_host::playback::PROXY_CAPABILITIES;
    use dvd_p4_host::video::{VideoCommand, VideoFeedback};

    let link_spec = link_spec.clone();
    let drive_spec = drive_spec.clone();
    let video_capacity = usize::from(PROXY_CAPABILITIES.video_credit_frames);
    let (video_sender, video_receiver) = mpsc::sync_channel::<VideoCommand>(video_capacity);
    let (feedback_sender, feedback_receiver) = mpsc::sync_channel::<VideoFeedback>(video_capacity);
    let (control_sender, control_receiver) =
        mpsc::sync_channel::<dvd_p4_host::playback::ProxyControl>(1);
    let keyboard_controls = control_sender.clone();
    thread::spawn(move || {
        use dvd_p4_companion_protocol::NavAction;
        use dvd_p4_host::playback::ProxyControl;
        use dvd_p4_player_core::presentation::{AudioSelection, ChapterSelection, PlayerCommand};
        use std::io::BufRead;
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let words: Vec<_> = line.split_whitespace().collect();
            let nav = match words.as_slice() {
                ["up"] => Some(NavAction::Up),
                ["down"] => Some(NavAction::Down),
                ["left"] => Some(NavAction::Left),
                ["right"] => Some(NavAction::Right),
                ["menu"] => Some(NavAction::RootMenu),
                ["enter"] => Some(NavAction::Activate),
                ["button", number] => number.parse::<u8>().ok().and_then(|button| match button {
                    0 => Some(NavAction::Activate),
                    1..=36 => Some(NavAction::Select(button)),
                    _ => None,
                }),
                ["number", number] => number
                    .parse::<u16>()
                    .ok()
                    .filter(|number| (1..=291).contains(number))
                    .map(NavAction::Numeric),
                ["point" | "click", x, y] => {
                    x.parse::<u16>()
                        .ok()
                        .zip(y.parse::<u16>().ok())
                        .map(|(x, y)| NavAction::Point {
                            x,
                            y,
                            activate: words[0] == "click",
                        })
                }
                _ => None,
            };
            if let Some(action) = nav {
                if control_sender.send(ProxyControl::Nav(action)).is_err() {
                    break;
                }
                continue;
            }
            let command = match words.as_slice() {
                ["chapter", number] => {
                    number
                        .parse::<u16>()
                        .ok()
                        .filter(|&n| n != 0)
                        .map(|chapter| {
                            PlayerCommand::Chapter(ChapterSelection {
                                title: start.selection.title,
                                chapter,
                            })
                        })
                }
                ["seek", seconds] => seconds
                    .parse::<u64>()
                    .ok()
                    .and_then(|seconds| seconds.checked_mul(720_000))
                    .map(PlayerCommand::Seek),
                ["audio", number] => number
                    .parse::<u16>()
                    .ok()
                    .filter(|&n| n != 0)
                    .map(|track| PlayerCommand::Audio(AudioSelection { track })),
                ["subtitle", number] => number
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=32).contains(n))
                    .map(|track| {
                        PlayerCommand::Subtitle(
                            dvd_p4_player_core::presentation::SubtitleSelection { track },
                        )
                    }),
                ["cc", number] => number
                    .parse::<u8>()
                    .ok()
                    .and_then(dvd_p4_player_core::presentation::CaptionChannel::from_number)
                    .map(PlayerCommand::Captions),
                ["subtitles", "on"] => Some(PlayerCommand::Subtitles(true)),
                ["subtitles", "off"] => Some(PlayerCommand::Subtitles(false)),
                ["pause"] => Some(PlayerCommand::Pause(true)),
                ["resume"] => Some(PlayerCommand::Pause(false)),
                _ => None,
            };
            let Some(command) = command else {
                eprintln!(
                    "proxy control: expected up/down/left/right, menu, point X Y, click X Y, button 0..36, enter, chapter N, seek SECONDS, audio N, subtitle N, cc 0..4, subtitles on/off, pause, or resume"
                );
                continue;
            };
            if control_sender.send(command.into()).is_err() {
                break;
            }
        }
    });
    let session = thread::spawn(move || {
        dvd_p4_host::playback::run_session(
            &link_spec,
            &drive_spec,
            start,
            first_play,
            output,
            &control_receiver,
            &video_sender,
            &feedback_receiver,
        )
    });
    let video_result =
        dvd_p4_host::video::run_video_session(video_receiver, feedback_sender, keyboard_controls);
    let session_result = session
        .join()
        .map_err(|_| "playback session worker panicked")?;
    video_result?;
    match session_result {
        Ok(()) | Err(dvd_p4_host::playback::PlaybackRunError::Closed) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn decode_to_raw(input_path: &Path, output_path: &Path) -> Result<(), Box<dyn Error>> {
    let mut input = File::open(input_path)?;
    let mut output = BufWriter::new(File::create(output_path)?);
    let report = decode_m2v(&mut input, DEFAULT_CHUNK_BYTES, |picture| {
        write_visible_frame(&mut output, picture.layout, picture.frame.as_ref())
    })?;
    output.flush()?;
    eprintln!(
        "frames={} visible_samples={} output_bytes={}",
        report.frames, report.visible_samples, report.visible_samples
    );
    Ok(())
}

fn compare_to_raw(input_path: &Path, reference_path: &Path) -> Result<(), Box<dyn Error>> {
    let mut input = File::open(input_path)?;
    let mut reference = File::open(reference_path)?;
    let report = compare_m2v(&mut input, &mut reference, DEFAULT_CHUNK_BYTES)?;
    println!("frames={}", report.decode.frames);
    print_plane_metrics("Y", report.y);
    print_plane_metrics("Cb", report.cb);
    print_plane_metrics("Cr", report.cr);
    print_plane_metrics("all", report.all_planes());
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
fn print_plane_metrics(name: &str, metrics: PlaneMetrics) {
    let differing_percent = if metrics.samples == 0 {
        0.0
    } else {
        metrics.differing_samples as f64 * 100.0 / metrics.samples as f64
    };
    println!(
        "plane={name} samples={} differing={} differing_percent={differing_percent:.6} max_abs={} mae={:.9} rmse={:.9} psnr_db={:.6}",
        metrics.samples,
        metrics.differing_samples,
        metrics.maximum_absolute_error,
        metrics.mean_absolute_error(),
        metrics.root_mean_squared_error(),
        metrics.peak_signal_to_noise_ratio()
    );
}

#[allow(clippy::cast_precision_loss)]
fn benchmark_path(path: &Path, iterations: u32) -> Result<(), Box<dyn Error>> {
    let read_started = Instant::now();
    let bytes = fs::read(path)?;
    let read_elapsed = read_started.elapsed();
    let report = benchmark_m2v(&bytes, iterations)?;
    println!(
        "input_bytes={} read_seconds={:.6} read_mib_per_second={:.3}",
        bytes.len(),
        read_elapsed.as_secs_f64(),
        bytes.len() as f64 / (1024.0 * 1024.0) / read_elapsed.as_secs_f64()
    );
    print_benchmark_run("decode", report.decode_only, bytes.len(), iterations);
    print_benchmark_run(
        "decode+hash",
        report.decode_and_hash,
        bytes.len(),
        iterations,
    );
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
fn print_benchmark_run(
    name: &str,
    run: dvd_p4_host::BenchmarkRun,
    input_bytes: usize,
    iterations: u32,
) {
    println!(
        "mode={name} iterations={iterations} frames={} seconds={:.6} frames_per_second={:.3} megapixels_per_second={:.3} input_mib_per_second={:.3}",
        run.decode.frames,
        run.elapsed.as_secs_f64(),
        run.frames_per_second(),
        run.megapixels_per_second(),
        input_bytes as f64 * f64::from(iterations) / (1024.0 * 1024.0) / run.elapsed.as_secs_f64()
    );
}

fn inspect_m2v(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut file = File::open(path)?;
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut buffer = vec![0_u8; 64 * 1_024];
    let mut count = 0_u64;

    loop {
        let read = read_retrying_interrupted(&mut file, &mut buffer)?;
        if read == 0 {
            break;
        }
        parser
            .push(&buffer[..read], |event| {
                count += 1;
                println!("{}", format_trace_event(&event));
            })
            .map_err(invalid_mpeg2)?;
    }

    let bytes = parser.position();
    parser
        .finish(|event| {
            count += 1;
            println!("{}", format_trace_event(&event));
        })
        .map_err(invalid_mpeg2)?;
    io::stdout().flush()?;
    eprintln!("header_events={count} bytes={bytes}");
    Ok(())
}

fn invalid_mpeg2(error: DecodeError) -> io::Error {
    let position = error.position();
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "MPEG-2 error at byte {:#x}, bit {}: {error:?}",
            position.byte_offset, position.bit_offset
        ),
    )
}

fn format_trace_event(event: &HeaderTraceEvent) -> String {
    match event {
        HeaderTraceEvent::SequenceHeader(header) => format!(
            "sequence_header prefix={} payload={} width={} height={} aspect={} frame_rate={} bit_rate_value={} vbv_buffer_size_value={} custom_matrices={}",
            header.position.byte_offset.saturating_sub(4),
            header.position.byte_offset,
            header.horizontal_size_value,
            header.vertical_size_value,
            aspect_name(header.aspect_ratio),
            frame_rate_name(header.frame_rate),
            header.bit_rate_value,
            header.vbv_buffer_size_value,
            matrix_name(
                header.intra_quantizer_matrix.is_some(),
                header.non_intra_quantizer_matrix.is_some()
            )
        ),
        HeaderTraceEvent::SequenceExtension {
            extension,
            parameters,
        } => format!(
            "sequence_extension prefix={} payload={} profile_level={:#04x} progressive={} chroma={} size_extension={:#x} bit_rate_extension={} vbv_extension={} low_delay={} frame_rate_extension={}/{}",
            extension.position.byte_offset.saturating_sub(4),
            extension.position.byte_offset,
            extension.profile_and_level_indication,
            extension.progressive_sequence,
            chroma_name(extension.chroma_format),
            (u16::from(extension.horizontal_size_extension) << 2)
                | u16::from(extension.vertical_size_extension),
            extension.bit_rate_extension,
            extension.vbv_buffer_size_extension,
            parameters.low_delay,
            parameters.frame_rate_extension_n,
            parameters.frame_rate_extension_d
        ),
        HeaderTraceEvent::SequenceDisplayExtension(extension) => {
            format_sequence_display_extension(extension)
        }
        HeaderTraceEvent::Group(group) => format!(
            "group prefix={} payload={} time_code={:02}:{:02}:{:02}:{:02} drop_frame={} closed={} broken={}",
            group.position.byte_offset.saturating_sub(4),
            group.position.byte_offset,
            group.time_code.hours,
            group.time_code.minutes,
            group.time_code.seconds,
            group.time_code.pictures,
            group.time_code.drop_frame,
            group.closed_gop,
            group.broken_link
        ),
        HeaderTraceEvent::Picture(picture) => format!(
            "picture prefix={} payload={} temporal_reference={} coding_type={} vbv_delay={:#06x} extra_information_bytes={}",
            picture.position.byte_offset.saturating_sub(4),
            picture.position.byte_offset,
            picture.temporal_reference,
            picture_type_name(picture.coding_type),
            picture.vbv_delay,
            picture.extra_information_bytes
        ),
        HeaderTraceEvent::PictureCodingExtension { coding, .. } => {
            format_picture_coding_extension(coding)
        }
        event @ (HeaderTraceEvent::PictureDisplayExtension(_)
        | HeaderTraceEvent::CopyrightExtension(_)
        | HeaderTraceEvent::OpaquePictureExtension { .. }) => format_picture_metadata_event(event),
        event @ HeaderTraceEvent::QuantMatrixExtension { .. } => format_quant_matrix_event(event),
        HeaderTraceEvent::Slice(slice) => format!(
            "slice prefix={} payload={} row={} quantizer_scale_code={} intra_slice={} picture_id={} extra_information_bytes={} macroblock_bit_offset={}",
            slice.position.byte_offset.saturating_sub(4),
            slice.position.byte_offset,
            slice.macroblock_row,
            slice.quantizer_scale_code,
            slice.intra_slice,
            slice
                .slice_picture_id
                .map_or_else(|| "none".to_owned(), |id| id.to_string()),
            slice.extra_information_bytes,
            slice.macroblock_bit_offset
        ),
        HeaderTraceEvent::UserData {
            start_code,
            payload_len,
        } => format!(
            "user_data prefix={} payload={} payload_len={payload_len}",
            start_code.prefix_offset, start_code.payload_offset
        ),
        HeaderTraceEvent::SequenceEnd(start_code) => format!(
            "sequence_end prefix={} payload={}",
            start_code.prefix_offset, start_code.payload_offset
        ),
    }
}

const fn opaque_picture_extension_name(identifier: u8) -> &'static str {
    match identifier {
        11 => "camera_parameters",
        12 => "itu_t",
        _ => "unknown",
    }
}

fn format_picture_coding_extension(coding: &dvd_p4_mpeg2::PictureCodingExtension) -> String {
    format!(
        "picture_coding_extension prefix={} payload={} f_code={},{},{},{} intra_dc_precision={} picture_structure={} frame_pred_frame_dct={} q_scale_type={} chroma_420_type={} progressive_frame={}",
        coding.position.byte_offset.saturating_sub(4),
        coding.position.byte_offset,
        coding.f_code[0][0],
        coding.f_code[0][1],
        coding.f_code[1][0],
        coding.f_code[1][1],
        coding.intra_dc_precision.syntax_value(),
        picture_structure_name(coding.picture_structure),
        coding.flags.frame_pred_frame_dct(),
        u8::from(coding.flags.q_scale_type()),
        coding.flags.chroma_420_type(),
        coding.flags.progressive_frame()
    )
}

fn format_picture_metadata_event(event: &HeaderTraceEvent) -> String {
    match event {
        HeaderTraceEvent::PictureDisplayExtension(extension) => format!(
            "picture_display_extension prefix={} payload={} frame_centre_offsets={:?}",
            extension.position.byte_offset.saturating_sub(4),
            extension.position.byte_offset,
            extension.frame_centre_offsets.as_slice()
        ),
        HeaderTraceEvent::CopyrightExtension(extension) => format!(
            "copyright_extension prefix={} payload={} copyright={} identifier={} original={} number={:#018x}",
            extension.position.byte_offset.saturating_sub(4),
            extension.position.byte_offset,
            extension.copyright_flag,
            extension.copyright_identifier,
            extension.original,
            extension.copyright_number
        ),
        HeaderTraceEvent::OpaquePictureExtension {
            start_code,
            identifier,
            payload_len,
        } => format!(
            "opaque_picture_extension prefix={} payload={} identifier={:#x} name={} payload_len={payload_len}",
            start_code.prefix_offset,
            start_code.payload_offset,
            identifier,
            opaque_picture_extension_name(*identifier)
        ),
        _ => unreachable!("caller passes only picture metadata events"),
    }
}

fn format_sequence_display_extension(extension: &dvd_p4_mpeg2::SequenceDisplayExtension) -> String {
    format!(
        "sequence_display_extension prefix={} payload={} video_format={:?} colour={:?} display={}x{}",
        extension.position.byte_offset.saturating_sub(4),
        extension.position.byte_offset,
        extension.display.video_format,
        extension.display.colour_description,
        extension.display.display_horizontal_size,
        extension.display.display_vertical_size,
    )
}

fn format_quant_matrix_event(event: &HeaderTraceEvent) -> String {
    let HeaderTraceEvent::QuantMatrixExtension {
        position,
        load_flags,
        intra_quantizer_matrix,
        non_intra_quantizer_matrix,
    } = event
    else {
        unreachable!("caller supplies a quantizer-matrix event")
    };
    format_quant_matrix_extension(
        *position,
        *load_flags,
        intra_quantizer_matrix.is_some(),
        non_intra_quantizer_matrix.is_some(),
    )
}

fn format_quant_matrix_extension(
    position: StreamPosition,
    load_flags: u8,
    applied_intra: bool,
    applied_non_intra: bool,
) -> String {
    format!(
        "quant_matrix_extension prefix={} payload={} custom_matrices={} applied_intra={applied_intra} applied_non_intra={applied_non_intra}",
        position.byte_offset.saturating_sub(4),
        position.byte_offset,
        matrix_extension_name(load_flags),
    )
}

const fn matrix_extension_name(load_flags: u8) -> &'static str {
    match load_flags {
        0b0000 => "none",
        0b0001 => "intra",
        0b0010 => "non-intra",
        0b0100 => "chroma-intra",
        0b1000 => "chroma-non-intra",
        _ => "multiple",
    }
}

const fn aspect_name(aspect: AspectRatio) -> &'static str {
    match aspect {
        AspectRatio::Square => "square",
        AspectRatio::Ratio4By3 => "4:3",
        AspectRatio::Ratio16By9 => "16:9",
        AspectRatio::Ratio221By1 => "2.21:1",
    }
}

const fn frame_rate_name(frame_rate: FrameRate) -> &'static str {
    match frame_rate {
        FrameRate::Fps23_976 => "24000/1001",
        FrameRate::Fps24 => "24",
        FrameRate::Fps25 => "25",
        FrameRate::Fps29_97 => "30000/1001",
        FrameRate::Fps30 => "30",
        FrameRate::Fps50 => "50",
        FrameRate::Fps59_94 => "60000/1001",
        FrameRate::Fps60 => "60",
    }
}

const fn chroma_name(chroma: ChromaFormat) -> &'static str {
    match chroma {
        ChromaFormat::Chroma420 => "4:2:0",
        ChromaFormat::Chroma422 => "4:2:2",
        ChromaFormat::Chroma444 => "4:4:4",
    }
}

const fn picture_type_name(coding_type: PictureCodingType) -> &'static str {
    match coding_type {
        PictureCodingType::I => "I",
        PictureCodingType::P => "P",
        PictureCodingType::B => "B",
    }
}

const fn picture_structure_name(structure: PictureStructure) -> &'static str {
    match structure {
        PictureStructure::TopField => "top-field",
        PictureStructure::BottomField => "bottom-field",
        PictureStructure::Frame => "frame",
    }
}

const fn matrix_name(intra: bool, non_intra: bool) -> &'static str {
    match (intra, non_intra) {
        (false, false) => "none",
        (true, false) => "intra",
        (false, true) => "non-intra",
        (true, true) => "intra,non-intra",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AspectRatio, DecodeLimits, FrameRate, HeaderTraceEvent, Mpeg2HeaderParser,
        format_trace_event,
    };
    use dvd_p4_host::HostFrameStore;
    use dvd_p4_mpeg2::{
        FrameAllocation, FrameLayout, FrameStore, SequenceParameters, StreamPosition,
    };

    const FIXTURE_HEX: &str =
        include_str!("../../../testdata/generated/streams/header-trace-progressive-intra.hex");

    #[test]
    fn formats_selected_header_trace_events() {
        let bytes: Vec<u8> = FIXTURE_HEX
            .split_ascii_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).expect("valid fixture hexadecimal"))
            .collect();
        let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
        let mut events = Vec::<HeaderTraceEvent>::new();
        parser
            .push(&bytes, |event| events.push(event))
            .expect("valid fixture");
        parser
            .finish(|event| events.push(event))
            .expect("complete fixture");

        // Syntax tests own parsing; these literals own the public CLI text.
        for (index, expected) in [
            (
                0,
                "sequence_header prefix=0 payload=4 width=720 height=576 aspect=16:9 frame_rate=25 bit_rate_value=15000 vbv_buffer_size_value=112 custom_matrices=none",
            ),
            (
                3,
                "picture prefix=30 payload=34 temporal_reference=0 coding_type=I vbv_delay=0xffff extra_information_bytes=0",
            ),
            (6, "sequence_end prefix=52 payload=56"),
        ] {
            assert_eq!(format_trace_event(&events[index]), expected);
        }
    }

    #[test]
    fn host_frame_store_freezes_zeroed_storage_without_copying_pixels() {
        let sequence = SequenceParameters {
            position: StreamPosition::byte(4),
            width: 17,
            height: 17,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            intra_quantizer_matrix: dvd_p4_mpeg2::IntraQuantizerMatrix::DEFAULT,
            non_intra_quantizer_matrix: dvd_p4_mpeg2::NonIntraQuantizerMatrix::DEFAULT,
            aspect_ratio: AspectRatio::Ratio4By3,
            progressive_sequence: true,
            frame_rate: FrameRate::Fps25,
            frame_rate_extension_n: 0,
            frame_rate_extension_d: 0,
            low_delay: false,
        };
        let layout = FrameLayout::for_sequence(sequence, DecodeLimits::default())
            .expect("tiny checked layout");
        let mut store = HostFrameStore;
        let FrameAllocation::Ready(frame) = store
            .try_allocate(layout)
            .expect("host allocation succeeds")
        else {
            panic!("host allocation is never temporarily unavailable")
        };
        assert_eq!(frame.len(), 1_536);
        assert!(frame.iter().all(|sample| *sample == 0));
        let pixel_address = frame.as_ptr();
        let shared = store.freeze(frame);
        assert_eq!(shared.as_ref().as_ptr(), pixel_address);
        assert_eq!(shared.as_ref(), shared.clone().as_ref());
    }
    #[test]
    fn play_source_and_engine_are_independent() {
        use dvd_p4_host::drive::DriveSpec;

        let parse = |options: &[&str]| {
            super::play_arguments(&mut options.iter().map(std::ffi::OsString::from))
        };
        let (local_iso, link, null, _) = parse(&["iso:disc.iso", "--chapter", "2"]).unwrap();
        assert!(matches!(local_iso.source, DriveSpec::Image(_)));
        assert!(link.is_none());
        assert!(!null);
        assert_eq!(local_iso.chapter, 2);
        assert!(!local_iso.first_play);
        assert!(parse(&["iso:disc.iso"]).unwrap().0.first_play);
        assert!(
            !parse(&["iso:disc.iso", "--end-chapter", "2"])
                .unwrap()
                .0
                .first_play
        );
        let (local_drive, link, _, _) = parse(&["/dev/sr0"]).unwrap();
        assert!(matches!(local_drive.source, DriveSpec::Path(_)));
        assert!(local_drive.first_play);
        assert!(link.is_none());
        let (automatic_drive, link, _, _) = parse(&[]).unwrap();
        assert!(matches!(automatic_drive.source, DriveSpec::Auto));
        assert!(automatic_drive.first_play);
        assert!(link.is_none());
        let (automatic_p4_drive, link, _, _) = parse(&["--p4", "usb", "--chapter", "2"]).unwrap();
        assert!(matches!(automatic_p4_drive.source, DriveSpec::Auto));
        assert_eq!(automatic_p4_drive.chapter, 2);
        assert!(!automatic_p4_drive.first_play);
        assert!(link.is_some());
        let (p4_iso, link, _, _) = parse(&["iso:disc.iso", "--p4", "usb"]).unwrap();
        assert!(matches!(p4_iso.source, DriveSpec::Image(_)));
        assert!(p4_iso.first_play);
        assert!(link.is_some());
        let (p4_drive, link, _, _) = parse(&["/dev/sr0", "--p4", "usb", "--first-play"]).unwrap();
        assert!(matches!(p4_drive.source, DriveSpec::Path(_)));
        assert!(p4_drive.first_play);
        assert!(link.is_some());
        assert!(
            parse(&["iso:disc.iso", "--audio", "2"])
                .unwrap()
                .0
                .first_play
        );
        assert!(
            !parse(&["iso:disc.iso", "--title", "1"])
                .unwrap()
                .0
                .first_play
        );
        assert_eq!(parse(&["/dev/sr0"]).unwrap().0.audio, 1);
        assert!(parse(&["/dev/sr0", "--null", "--title", "1"]).unwrap().2);
        assert_eq!(
            parse(&[
                "/dev/sr0",
                "--null",
                "--null-seconds",
                "600",
                "--title",
                "1"
            ])
            .unwrap()
            .3,
            Some(600)
        );
        assert!(parse(&["/dev/sr0", "--null-seconds", "600"]).is_err());
        assert!(parse(&["/dev/sr0", "--null", "--null-seconds", "0"]).is_err());
        assert!(parse(&["/dev/sr0", "--null", "--p4", "usb"]).is_err());
        assert!(parse(&["/dev/sr0", "--null", "--end-chapter", "2"]).is_err());
        assert!(parse(&["/dev/sr0", "--null", "--null"]).is_err());
        assert!(parse(&["usb"]).is_err());
        assert!(parse(&["usb:0e8d:1887"]).is_err());
        assert!(parse(&["/dev/sr0", "--p4", "usb", "--stereo"]).is_ok());
        assert!(
            parse(&[
                "/dev/sr0",
                "--p4",
                "usb",
                "--speaker-map",
                "FL,FR,FC,LFE,SL,SR"
            ])
            .is_ok()
        );
        for options in [
            vec!["/dev/sr0", "--audio", "0"],
            vec!["/dev/sr0", "--audio", "9"],
            vec!["/dev/sr0", "--audio"],
            vec!["/dev/sr0", "--audio", "2", "--audio", "3"],
            vec!["/dev/sr0", "--first-play", "--chapter", "2"],
            vec!["/dev/sr0", "--first-play", "--first-play"],
            vec!["/dev/sr0", "--p4"],
            vec!["/dev/sr0", "--p4", "usb", "--p4", "usb"],
            vec!["/dev/sr0", "--p4", "usb", "--end-chapter", "2"],
        ] {
            assert!(parse(&options).is_err());
        }
    }
}
