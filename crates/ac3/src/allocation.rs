//! Integer bit allocation, ETSI TS 102 366 V1.4.1, 6.2.2 and 6.2.3.
use crate::{Coefficient, numeric::LOG_ADD};

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(crate) struct Parameters {
    pub(crate) slow_decay: i32,
    pub(crate) fast_decay: i32,
    pub(crate) slow_gain: i32,
    pub(crate) knee: i32,
    pub(crate) floor: i32,
    pub(crate) coarse_snr: i32,
    pub(crate) fast_leak: i32,
    pub(crate) slow_leak: i32,
}

// Reuse is valid only when every input to the normative allocation is equal.
// The key is discarded at each AC-3 frame boundary by Channel::reset.
#[derive(Clone, Copy, Eq, PartialEq)]
struct AllocationKey {
    start: usize,
    end: usize,
    exponents: [u8; 256],
    fine_snr: i32,
    fast_gain: i32,
    delta: [i32; 50],
    parameters: Parameters,
    rate: usize,
    all_zero_snr: bool,
}

pub(crate) struct Channel {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) exponents: [u8; 256],
    pub(crate) bap: [u8; 256],
    pub(crate) coeff: [Coefficient; 256],
    pub(crate) fine_snr: i32,
    pub(crate) fast_gain: i32,
    pub(crate) delta: [i32; 50],
    pub(crate) has_exponents: bool,
    pub(crate) has_snr: bool,
    pub(crate) has_delta: bool,
    allocation_key: Option<AllocationKey>,
}
impl Default for Channel {
    fn default() -> Self {
        Self {
            start: 0,
            end: 0,
            exponents: [0; 256],
            bap: [0; 256],
            coeff: [0.0; 256],
            fine_snr: 0,
            fast_gain: 0,
            delta: [0; 50],
            has_exponents: false,
            has_snr: false,
            has_delta: false,
            allocation_key: None,
        }
    }
}

impl Channel {
    pub(crate) fn reset(&mut self) {
        self.start = 0;
        self.end = 0;
        self.exponents.fill(0);
        self.bap.fill(0);
        self.coeff.fill(0.0);
        self.fine_snr = 0;
        self.fast_gain = 0;
        self.delta.fill(0);
        self.has_exponents = false;
        self.has_snr = false;
        self.has_delta = false;
        self.allocation_key = None;
    }
}

// Thresholds in units of 16 from Table 6.15. This small set of normative
// constants is not replaced by a psychoacoustic approximation.
const HEARING: [[u8; 50]; 3] = [
    [
        77, 77, 68, 64, 62, 60, 59, 59, 58, 58, 58, 58, 58, 57, 57, 57, 56, 56, 55, 55, 54, 54, 53,
        53, 52, 52, 51, 50, 49, 48, 47, 47, 47, 47, 48, 49, 52, 57, 62, 66, 70, 73, 74, 70, 68, 68,
        82, 128, 132, 132,
    ],
    [
        79, 79, 70, 65, 62, 61, 60, 59, 59, 58, 58, 58, 58, 58, 57, 57, 57, 56, 56, 56, 55, 55, 54,
        54, 53, 53, 52, 52, 50, 49, 48, 47, 47, 47, 47, 48, 50, 53, 57, 62, 66, 69, 74, 73, 70, 68,
        72, 99, 132, 132,
    ],
    [
        88, 88, 75, 69, 66, 63, 62, 61, 60, 59, 59, 59, 58, 58, 58, 58, 58, 58, 58, 58, 57, 57, 57,
        57, 56, 56, 56, 55, 54, 53, 52, 51, 50, 49, 48, 47, 47, 47, 48, 49, 51, 53, 60, 65, 71, 74,
        70, 68, 69, 78,
    ],
];

pub(crate) const fn band_start(band: usize) -> usize {
    match band {
        0..=28 => band,
        29..=35 => 28 + (band - 28) * 3,
        36..=41 => 49 + (band - 35) * 6,
        42..=45 => 85 + (band - 41) * 12,
        _ => 133 + (band - 45) * 24,
    }
}
fn band_of(bin: usize) -> usize {
    (0..50).rfind(|&band| band_start(band) <= bin).unwrap_or(0)
}
fn low_comp(previous: i32, a: i32, b: i32, band: usize) -> i32 {
    if band >= 20 {
        return (previous - 128).max(0);
    }
    if a + 256 == b {
        if band < 7 { 384 } else { 320 }
    } else if a > b {
        (previous - 64).max(0)
    } else {
        previous
    }
}
fn pointer(address: i32) -> u8 {
    match address {
        ..=0 => 0,
        1..=5 => 1,
        6..=7 => 2,
        8..=10 => 3,
        11..=12 => 4,
        13..=14 => 5,
        15..=18 => 6,
        19..=22 => 7,
        23..=26 => 8,
        27..=30 => 9,
        31..=34 => 10,
        35..=38 => 11,
        39..=42 => 12,
        43..=46 => 13,
        47..=54 => 14,
        _ => 15,
    }
}

pub(crate) fn allocate(ch: &mut Channel, p: &Parameters, rate: usize, all_zero_snr: bool) {
    let key = AllocationKey {
        start: ch.start,
        end: ch.end,
        exponents: ch.exponents,
        fine_snr: ch.fine_snr,
        fast_gain: ch.fast_gain,
        delta: ch.delta,
        parameters: *p,
        rate,
        all_zero_snr,
    };
    if ch.allocation_key == Some(key) {
        return;
    }
    ch.allocation_key = Some(key);
    ch.bap.fill(0);
    if all_zero_snr {
        return;
    }
    let mut psd = [0; 256];
    for (bin, value) in psd.iter_mut().enumerate().take(ch.end).skip(ch.start) {
        *value = 3072 - i32::from(ch.exponents[bin]) * 128;
    }
    let first = band_of(ch.start);
    let last = band_of(ch.end - 1) + 1;
    let mut power = [0; 50];
    let mut excitation = [0; 50];
    for (band, value) in power.iter_mut().enumerate().take(last).skip(first) {
        let start = ch.start.max(band_start(band));
        let end = ch.end.min(band_start(band + 1));
        *value = psd[start];
        for &bin_power in &psd[start + 1..end] {
            let address = ((*value - bin_power).unsigned_abs() / 2).min(255) as usize;
            *value = (*value).max(bin_power) + LOG_ADD[address];
        }
    }
    let mut fast = p.fast_leak;
    let mut slow = p.slow_leak;
    let mut begin = first;
    if first == 0 {
        let mut low = low_comp(0, power[0], power[1], 0);
        excitation[0] = power[0] - ch.fast_gain - low;
        low = low_comp(low, power[1], power[2], 1);
        excitation[1] = power[1] - ch.fast_gain - low;
        begin = 7;
        for band in 2..7 {
            if last != 7 || band != 6 {
                low = low_comp(low, power[band], power[band + 1], band);
            }
            fast = power[band] - ch.fast_gain;
            slow = power[band] - p.slow_gain;
            excitation[band] = fast - low;
            if (last != 7 || band != 6) && power[band] <= power[band + 1] {
                begin = band + 1;
                break;
            }
        }
        for band in begin..last.min(22) {
            if last != 7 || band != 6 {
                low = low_comp(low, power[band], power[band + 1], band);
            }
            fast = (fast - p.fast_decay).max(power[band] - ch.fast_gain);
            slow = (slow - p.slow_decay).max(power[band] - p.slow_gain);
            excitation[band] = (fast - low).max(slow);
        }
        begin = 22;
    }
    for band in begin..last {
        fast = (fast - p.fast_decay).max(power[band] - ch.fast_gain);
        slow = (slow - p.slow_decay).max(power[band] - p.slow_gain);
        excitation[band] = fast.max(slow);
    }
    let snr = ((p.coarse_snr - 15) * 16 + ch.fine_snr) * 4;
    for band in first..last {
        if power[band] < p.knee {
            excitation[band] += (p.knee - power[band]) / 4;
        }
        let mask = excitation[band].max(i32::from(HEARING[rate][band]) * 16) + ch.delta[band];
        let quantized = ((mask - snr - p.floor).max(0) & 0x1fe0) + p.floor;
        let start = ch.start.max(band_start(band));
        let end = ch.end.min(band_start(band + 1));
        for (bin, &value) in psd.iter().enumerate().take(end).skip(start) {
            ch.bap[bin] = pointer(((value - quantized) >> 5).clamp(0, 63));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Channel, Parameters, allocate};

    fn matches_fresh(ch: &mut Channel, parameters: &Parameters, rate: usize, zero: bool) {
        let mut fresh = Channel {
            start: ch.start,
            end: ch.end,
            exponents: ch.exponents,
            fine_snr: ch.fine_snr,
            fast_gain: ch.fast_gain,
            delta: ch.delta,
            ..Channel::default()
        };
        allocate(ch, parameters, rate, zero);
        allocate(&mut fresh, parameters, rate, zero);
        assert_eq!(ch.bap, fresh.bap);
    }

    #[test]
    fn allocation_reuse_tracks_every_normative_input() {
        let mut ch = Channel {
            end: 253,
            fine_snr: 8,
            fast_gain: 256,
            ..Channel::default()
        };
        for (bin, exponent) in ch.exponents.iter_mut().enumerate() {
            *exponent = 8 + u8::try_from(bin % 8).unwrap();
        }
        let mut parameters = Parameters {
            slow_decay: 64,
            fast_decay: 128,
            slow_gain: 384,
            knee: 2048,
            floor: 512,
            coarse_snr: 32,
            ..Parameters::default()
        };
        matches_fresh(&mut ch, &parameters, 0, false);
        matches_fresh(&mut ch, &parameters, 0, false);
        ch.exponents[49] += 1;
        matches_fresh(&mut ch, &parameters, 0, false);
        ch.delta[17] = 64;
        matches_fresh(&mut ch, &parameters, 0, false);
        ch.fine_snr += 1;
        matches_fresh(&mut ch, &parameters, 0, false);
        ch.fast_gain += 64;
        matches_fresh(&mut ch, &parameters, 0, false);
        parameters.floor += 64;
        matches_fresh(&mut ch, &parameters, 0, false);
        matches_fresh(&mut ch, &parameters, 1, false);
        matches_fresh(&mut ch, &parameters, 1, true);
        matches_fresh(&mut ch, &parameters, 1, false);
        ch.start = 37;
        matches_fresh(&mut ch, &parameters, 1, false);
        ch.reset();
        ch.start = 37;
        ch.end = 253;
        matches_fresh(&mut ch, &parameters, 1, false);
    }
}
