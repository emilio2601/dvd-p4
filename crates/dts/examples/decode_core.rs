//! Decode a generated, single-subframe stereo or 5.1 Core stream to F64LE PCM.
//! This tool supports black-box comparison during decoder development.

use dvd_p4_dts::{CodedSubframe, CoreHeader, PredictionState, SubframeSideInfo, Synthesis};
use std::{
    env, fs,
    io::{self, Write},
};

#[allow(clippy::large_stack_arrays)] // The diagnostic tool uses fixed Core workspaces.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args().nth(1).ok_or("DTS input path required")?;
    let bytes = fs::read(path)?;
    let mut offset = 0;
    let mut synth = Synthesis::new();
    let mut prediction = PredictionState::new();
    let mut stdout = io::stdout().lock();
    while offset < bytes.len() {
        let header = CoreHeader::parse(&bytes[offset..]).map_err(|e| format!("{e:?}"))?;
        let stereo = header.primary_channels == 2 && header.lfe_interpolation == 0;
        let surround = header.frame.channel_arrangement == 9
            && header.primary_channels == 5
            && header.lfe_interpolation != 0;
        if (!stereo && !surround) || header.subframes != 1 {
            return Err("tool accepts single-subframe stereo or 5.1 Core frames only".into());
        }
        let frame = &bytes[offset..offset + header.frame.frame_len];
        prediction.start_frame(header.predictor_history);
        let side = SubframeSideInfo::parse_first(frame, &header).map_err(|e| format!("{e:?}"))?;
        let coded =
            CodedSubframe::parse_first(frame, &header, &side).map_err(|e| format!("{e:?}"))?;
        let mut subbands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
        coded
            .dequantize_with_history(&header, &side, &mut subbands, &mut prediction)
            .map_err(|e| format!("{e:?}"))?;
        let mut pcm = [0.0; 512 * 5];
        let samples = synth
            .synthesize(&header, side.subsubframes, &subbands, &mut pcm)
            .map_err(|e| format!("{e:?}"))?;
        let mut lfe = [0.0; 512];
        if surround {
            synth
                .synthesize_lfe(&header, &coded, &mut lfe)
                .map_err(|e| format!("{e:?}"))?;
        }
        for i in 0..samples {
            if stereo {
                for &value in &pcm[i * 2..i * 2 + 2] {
                    stdout.write_all(&(value / 32768.0).to_le_bytes())?;
                }
            } else {
                // ETSI Table 5-4: Core order is C,L,R,SL,SR.
                for value in [
                    pcm[i * 5 + 1],
                    pcm[i * 5 + 2],
                    pcm[i * 5],
                    lfe[i],
                    pcm[i * 5 + 3],
                    pcm[i * 5 + 4],
                ] {
                    stdout.write_all(&(value / 32768.0).to_le_bytes())?;
                }
            }
        }
        offset += header.frame.frame_len;
    }
    Ok(())
}
