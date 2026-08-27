use std::io::{self, Read};

use dvd_p4_mpeg2::FrameLayout;

use crate::{DecodeReport, HostDecodeError, HostDecodedPicture, decode_m2v};

/// Aggregate error measurements for one visible sample plane.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlaneMetrics {
    pub samples: u64,
    pub differing_samples: u64,
    pub maximum_absolute_error: u8,
    pub sum_absolute_error: u128,
    pub sum_squared_error: u128,
}

impl PlaneMetrics {
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn mean_absolute_error(self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        self.sum_absolute_error as f64 / self.samples as f64
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn root_mean_squared_error(self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        (self.sum_squared_error as f64 / self.samples as f64).sqrt()
    }

    #[must_use]
    pub fn peak_signal_to_noise_ratio(self) -> f64 {
        let rmse = self.root_mean_squared_error();
        if rmse == 0.0 {
            return f64::INFINITY;
        }
        20.0 * (255.0 / rmse).log10()
    }

    fn record(&mut self, actual: u8, expected: u8) {
        let difference = actual.abs_diff(expected);
        self.samples += 1;
        if difference != 0 {
            self.differing_samples += 1;
        }
        self.maximum_absolute_error = self.maximum_absolute_error.max(difference);
        self.sum_absolute_error += u128::from(difference);
        self.sum_squared_error += u128::from(difference) * u128::from(difference);
    }
}

/// Visible-sample comparison totals for a complete stream.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ComparisonReport {
    pub decode: DecodeReport,
    pub y: PlaneMetrics,
    pub cb: PlaneMetrics,
    pub cr: PlaneMetrics,
}

impl ComparisonReport {
    #[must_use]
    pub const fn all_planes(self) -> PlaneMetrics {
        PlaneMetrics {
            samples: self.y.samples + self.cb.samples + self.cr.samples,
            differing_samples: self.y.differing_samples
                + self.cb.differing_samples
                + self.cr.differing_samples,
            maximum_absolute_error: max_u8(
                self.y.maximum_absolute_error,
                max_u8(
                    self.cb.maximum_absolute_error,
                    self.cr.maximum_absolute_error,
                ),
            ),
            sum_absolute_error: self.y.sum_absolute_error
                + self.cb.sum_absolute_error
                + self.cr.sum_absolute_error,
            sum_squared_error: self.y.sum_squared_error
                + self.cb.sum_squared_error
                + self.cr.sum_squared_error,
        }
    }
}

/// Compares decoded visible samples with packed Y, Cb, Cr reference frames.
///
/// # Errors
///
/// Returns a host decode error for input, syntax, allocation, or reference
/// length failures.
pub fn compare_m2v(
    input: &mut impl Read,
    reference: &mut impl Read,
    chunk_bytes: usize,
) -> Result<ComparisonReport, HostDecodeError> {
    let mut report = ComparisonReport::default();
    let decode = decode_m2v(input, chunk_bytes, |picture| {
        compare_picture(reference, &picture, &mut report)
    })
    .map_err(|error| match error {
        HostDecodeError::EventConsumer(error) => HostDecodeError::Reference(error),
        error => error,
    })?;
    let mut trailing = [0_u8; 1];
    if read_retrying_interrupted(reference, &mut trailing).map_err(HostDecodeError::Reference)? != 0
    {
        return Err(HostDecodeError::Reference(io::Error::new(
            io::ErrorKind::InvalidData,
            "reference contains samples after the final decoded picture",
        )));
    }
    report.decode = decode;
    Ok(report)
}

fn compare_picture(
    reference: &mut impl Read,
    picture: &HostDecodedPicture,
    report: &mut ComparisonReport,
) -> io::Result<()> {
    let mut expected_row = vec![0_u8; usize::from(picture.layout.visible_width)];
    compare_plane(
        reference,
        picture.frame.as_ref(),
        picture.layout,
        Plane::Y,
        &mut expected_row,
        &mut report.y,
    )?;
    compare_plane(
        reference,
        picture.frame.as_ref(),
        picture.layout,
        Plane::Cb,
        &mut expected_row,
        &mut report.cb,
    )?;
    compare_plane(
        reference,
        picture.frame.as_ref(),
        picture.layout,
        Plane::Cr,
        &mut expected_row,
        &mut report.cr,
    )
}

#[derive(Clone, Copy)]
enum Plane {
    Y,
    Cb,
    Cr,
}

fn compare_plane(
    reference: &mut impl Read,
    actual: &[u8],
    layout: FrameLayout,
    plane: Plane,
    expected_row: &mut [u8],
    metrics: &mut PlaneMetrics,
) -> io::Result<()> {
    let (offset, stride, width, height, name) = match plane {
        Plane::Y => (
            0,
            layout.y_stride,
            usize::from(layout.visible_width),
            usize::from(layout.visible_height),
            "Y",
        ),
        Plane::Cb => (
            layout.cb_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
            "Cb",
        ),
        Plane::Cr => (
            layout.cr_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
            "Cr",
        ),
    };

    for row in 0..height {
        if let Err(error) = reference.read_exact(&mut expected_row[..width]) {
            return Err(io::Error::new(
                error.kind(),
                format!("reference ended in {name} row {row}: {error}"),
            ));
        }
        let start = offset + row * stride;
        for (&actual, &expected) in actual[start..start + width]
            .iter()
            .zip(&expected_row[..width])
        {
            metrics.record(actual, expected);
        }
    }
    Ok(())
}

fn read_retrying_interrupted(input: &mut impl Read, dst: &mut [u8]) -> io::Result<usize> {
    loop {
        match input.read(dst) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

const fn max_u8(left: u8, right: u8) -> u8 {
    if left > right { left } else { right }
}
