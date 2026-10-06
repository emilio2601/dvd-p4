//! Linux default output speaker map from ALSA and WirePlumber.

use super::SurroundMap;
use alsa::device_name::HintIter;
use cpal::traits::DeviceTrait;
use std::process::Command;

pub(super) fn device_map(device: &cpal::Device) -> Option<SurroundMap> {
    // CPAL opens the ALSA "default" PCM. A PipeWire sink map applies to this
    // stream only when that PCM routes through PipeWire.
    if device.id().ok()?.id() != "default" || !default_alsa_pcm_is_pipewire() {
        return None;
    }
    let output = Command::new("wpctl")
        .args(["inspect", "@DEFAULT_AUDIO_SINK@"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_sink_map(std::str::from_utf8(&output.stdout).ok()?)
}

fn default_alsa_pcm_is_pipewire() -> bool {
    HintIter::new_str(None, "pcm").ok().is_some_and(|hints| {
        hints.into_iter().any(|hint| {
            hint.name.as_deref() == Some("default")
                && hint.desc.as_deref().is_some_and(|description| {
                    description.to_ascii_lowercase().contains("pipewire")
                })
        })
    })
}

fn parse_sink_map(text: &str) -> Option<SurroundMap> {
    if property(text, "media.class")? != "Audio/Sink" || property(text, "audio.channels")? != "6" {
        return None;
    }
    let positions = property(text, "audio.position")?
        .strip_prefix('[')?
        .strip_suffix(']')?;
    let mut indices = [0; 6];
    let mut parts = positions
        .split(|character: char| character.is_ascii_whitespace() || character == ',')
        .filter(|part| !part.is_empty());
    for index in &mut indices {
        *index = match parts.next()? {
            "FL" => 0,
            "FR" => 1,
            "FC" => 2,
            "LFE" => 3,
            "SL" | "RL" => 4,
            "SR" | "RR" => 5,
            _ => return None,
        };
    }
    if parts.next().is_some() {
        return None;
    }
    SurroundMap::from_indices(indices)
}

fn property<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let line = line.trim_start().trim_start_matches('*').trim_start();
        let (key, value) = line.split_once(" = ")?;
        (key == name)
            .then(|| value.strip_prefix('"')?.strip_suffix('"'))
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINK: &str = "id 53, type PipeWire:Interface:Node\n    media.class = \"Audio/Sink\"\n    audio.channels = \"6\"\n    audio.position = \"[ FL, FR, FC, LFE, SL, SR ]\"\n";

    #[test]
    fn reads_six_speaker_positions() {
        assert_eq!(parse_sink_map(SINK), Some(SurroundMap::STANDARD));
        assert_eq!(
            parse_sink_map(&SINK.replace("FL, FR, FC, LFE, SL, SR", "FL, FC, FR, RL, RR, LFE"))
                .unwrap()
                .indices(),
            [0, 2, 1, 4, 5, 3]
        );
    }

    #[test]
    fn rejects_stereo_and_ambiguous_sinks() {
        assert_eq!(
            parse_sink_map(&SINK.replace("audio.channels = \"6\"", "audio.channels = \"2\"")),
            None
        );
        assert_eq!(parse_sink_map(&SINK.replace("SL, SR", "SL, SL")), None);
        assert_eq!(
            parse_sink_map(&SINK.replace("Audio/Sink", "Audio/Source")),
            None
        );
        assert_eq!(parse_sink_map(&SINK.replace("SL, SR", "SL, SR, RC")), None);
    }
}
