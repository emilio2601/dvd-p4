use std::time::{Duration, Instant};

use crate::{DEFAULT_CHUNK_BYTES, DecodeReport, HostDecodeError, decode_m2v_bytes};

#[derive(Clone, Copy, Debug)]
pub struct BenchmarkRun {
    pub elapsed: Duration,
    pub decode: DecodeReport,
}

impl BenchmarkRun {
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn frames_per_second(self) -> f64 {
        self.decode.frames as f64 / self.elapsed.as_secs_f64()
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn megapixels_per_second(self) -> f64 {
        self.decode.visible_luma_pixels as f64 / 1_000_000.0 / self.elapsed.as_secs_f64()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BenchmarkReport {
    pub iterations: u32,
    pub input_bytes: usize,
    pub decode_only: BenchmarkRun,
}

/// Times in-memory decode after one warm-up pass.
///
/// # Errors
///
/// Returns a host decode error for zero iterations or any invalid input stream.
pub fn benchmark_m2v(bytes: &[u8], iterations: u32) -> Result<BenchmarkReport, HostDecodeError> {
    if iterations == 0 {
        return Err(HostDecodeError::InvalidBenchmarkIterations);
    }

    decode_m2v_bytes(bytes, DEFAULT_CHUNK_BYTES, |_| Ok(()))?;

    let started = Instant::now();
    let mut total = DecodeReport::default();
    for _ in 0..iterations {
        let report = decode_m2v_bytes(bytes, DEFAULT_CHUNK_BYTES, |_| Ok(()))?;
        total.frames += report.frames;
        total.visible_luma_pixels += report.visible_luma_pixels;
        total.visible_samples += report.visible_samples;
    }
    Ok(BenchmarkReport {
        iterations,
        input_bytes: bytes.len(),
        decode_only: BenchmarkRun {
            elapsed: started.elapsed(),
            decode: total,
        },
    })
}
