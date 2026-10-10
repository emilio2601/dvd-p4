//! Read-only disc inventory and bounded compatibility audit.
//! Sources and coverage rules: `docs/DVD_AUDIT.md`.
mod decode;
mod inventory;
mod report;
mod scan;
mod seek;
use crate::dvd_source::DvdBlockDevice;
use dvd_p4_host::drive::DriveSpec;
use dvd_p4_udf::UdfReader;
use inventory::Vob;
use report::{Counts, Location, row};
use std::{
    collections::BTreeSet,
    error::Error,
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Write},
    path::PathBuf,
    time::Instant,
};
fn invalid(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{error:?}"))
}
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[allow(clippy::too_many_lines)] // Parse audit options, verify restart identity, and run ordered phases.
pub(crate) fn run(args: &mut impl Iterator<Item = OsString>) -> Result<()> {
    let source = DriveSpec::parse(&args.next().ok_or("audit-dvd needs SOURCE")?)?;
    let mut report = None;
    let mut resume = false;
    let mut seek_probes = false;
    let mut metadata_only = false;
    let mut maximum = u64::MAX;
    let mut decode_frames = 0;
    let mut decode_budget = 10000;
    let mut budget_seen = false;
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--report") if report.is_none() => {
                report = Some(PathBuf::from(args.next().ok_or("--report needs PATH")?));
            }
            Some("--resume") if !resume => resume = true,
            Some("--seek-probes") if !seek_probes => seek_probes = true,
            Some("--metadata-only") if !metadata_only => metadata_only = true,
            Some("--decode-frames") if decode_frames == 0 => {
                decode_frames = args
                    .next()
                    .ok_or("--decode-frames needs N")?
                    .to_str()
                    .ok_or("N is not UTF-8")?
                    .parse()?;
                if decode_frames == 0 || decode_frames > 10000 {
                    return Err("--decode-frames must be in 1..=10000".into());
                }
            }
            Some("--decode-budget") if !budget_seen => {
                budget_seen = true;
                decode_budget = args
                    .next()
                    .ok_or("--decode-budget needs N")?
                    .to_str()
                    .ok_or("N is not UTF-8")?
                    .parse()?;
                if decode_budget == 0 {
                    return Err("--decode-budget must be positive".into());
                }
            }
            Some("--max-sectors") if maximum == u64::MAX => {
                maximum = args
                    .next()
                    .ok_or("--max-sectors needs N")?
                    .to_str()
                    .ok_or("N is not UTF-8")?
                    .parse()?;
                if maximum == 0 {
                    return Err("--max-sectors must be positive".into());
                }
            }
            _ => {
                return Err(format!(
                    "unknown or repeated audit option: {}",
                    option.to_string_lossy()
                )
                .into());
            }
        }
    }
    let path = report.ok_or("audit-dvd needs --report PATH")?;
    let started = Instant::now();
    let mut udf = UdfReader::mount(DvdBlockDevice::open(&source)?)
        .map_err(|error| io::Error::other(format!("audit mount: {error:?}")))?;
    eprintln!("audit metadata inventory started");
    let inventory = inventory::load(&mut udf)?;
    let previous = if resume {
        std::fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let completed = completed_files(&previous, &inventory.identity)?;
    let mut output = if resume {
        OpenOptions::new().append(true).open(&path)?
    } else {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?
    };
    if !resume {
        row(
            &mut output,
            "identity",
            "disc",
            &inventory.identity,
            1,
            "SHA-256 of IFO contents and resolved VOB extents; verified on resume",
        )?;
        row(
            &mut output,
            "limit",
            "audit",
            "scope",
            1,
            "all VIDEO_TS directory entries inventoried; standard IFO/BUP/VOB contents checked; other file bodies and unallocated sectors untested",
        )?;
        row(
            &mut output,
            "limit",
            "audit",
            "decode",
            1,
            "syntax scan does not decode video slices or compressed audio bodies; physical angles are inventoried, not concatenated for decode",
        )?;
    }
    row(
        &mut output,
        "begin",
        "metadata",
        "inventory",
        1,
        "new metadata inventory; replaces earlier metadata statistics",
    )?;
    inventory.counts.write(&mut output, "metadata")?;
    let expected: u64 = inventory
        .vobs
        .iter()
        .map(|vob| vob.file.information_length / 2048)
        .sum();
    row(
        &mut output,
        "inventory",
        "disc",
        "vob_files",
        inventory.vobs.len() as u64,
        &format!("expected_sectors={expected}"),
    )?;
    let mut attempted = 0;
    let mut finished = completed.len();
    for vob in &inventory.vobs {
        if completed.contains(&vob.name) {
            eprintln!("audit resume skips {}", vob.name);
            continue;
        }
        if metadata_only || attempted >= maximum {
            break;
        }
        let extents: Vec<_> = inventory
            .vobs
            .iter()
            .filter(|file| {
                file.scope == vob.scope
                    && (file.name.ends_with("_0.VOB") == vob.name.ends_with("_0.VOB"))
            })
            .map(|file| file.file)
            .collect();
        udf.device_mut().register_css_scope(vob.scope, &extents)?;
        eprintln!(
            "audit {} lba={} sectors={}",
            vob.name,
            vob.file.first_lba.0,
            vob.file.information_length / 2048
        );
        let (read, complete) = scan::file(&mut udf, vob, maximum - attempted, &mut output)?;
        attempted += read;
        finished += usize::from(complete);
    }
    if decode_frames != 0 {
        decode::run(
            &mut udf,
            &inventory,
            decode_frames,
            decode_budget,
            &mut output,
        )?;
    }
    if seek_probes {
        seek::run(&mut udf, &inventory, &mut output)?;
    }
    row(
        &mut output,
        "summary",
        "audit",
        "syntax_scan",
        attempted,
        &format!(
            "complete_files={finished}/{} expected_sectors={expected} elapsed_seconds={:.3} metadata_only={metadata_only}",
            inventory.vobs.len(),
            started.elapsed().as_secs_f64()
        ),
    )?;
    output.flush()?;
    println!(
        "audit report={} complete_files={finished}/{} attempted_sectors={attempted} elapsed_seconds={:.3}",
        path.display(),
        inventory.vobs.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
fn completed_files(previous: &str, identity: &str) -> Result<BTreeSet<String>> {
    if previous.is_empty() {
        return Ok(BTreeSet::new());
    }
    let expected = format!("identity\tdisc\t{identity}\t1\t");
    if !previous
        .lines()
        .next()
        .is_some_and(|line| line.starts_with(&expected))
    {
        return Err("resume refused: disc metadata/extent identity differs".into());
    }
    Ok(previous
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            (fields.next() == Some("complete"))
                .then(|| fields.next().map(str::to_owned))
                .flatten()
        })
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_requires_matching_metadata_and_completed_file_marker() {
        let text = "identity\tdisc\tabc\t1\tverified\ncoverage\tA.VOB\tx\t4\tpartial\ncomplete\tB.VOB\tx\t8\tok\n";
        assert_eq!(
            completed_files(text, "abc").unwrap(),
            BTreeSet::from(["B.VOB".to_owned()])
        );
        assert!(completed_files(text, "def").is_err());
    }
}
