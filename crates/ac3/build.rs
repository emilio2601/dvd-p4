// Numerical tables derived from ETSI TS 102 366 V1.4.1, 6.2.2.3 and 6.9.4.
// Host-only generation keeps transcendental functions out of the no_std crate.
#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
use std::{env, f64::consts::PI, fmt::Write, fs, path::PathBuf};

fn bessel_i0(x: f64) -> f64 {
    let mut term = 1.0;
    let mut sum = term;
    for k in 1..80 {
        term *= x * x / (4.0 * f64::from(k * k));
        sum += term;
    }
    sum
}

fn array(out: &mut String, name: &str, values: &[f64]) {
    writeln!(out, "pub(crate) const {name}: [f64; {}] = [", values.len()).unwrap();
    for value in values {
        writeln!(out, "{value:.17e},").unwrap();
    }
    out.push_str("];\n");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mut out = String::new();
    // The log-power scale is 128 units per 6 dB. Truncation reproduces
    // all 256 entries of Table 6.14 (not the near approximation using log2).
    out.push_str("pub(crate) const LOG_ADD: [i32; 256] = [\n");
    for i in 0..256 {
        let value =
            (1280.0 / 6.0 * (1.0 + 10_f64.powf(-f64::from(i) * 12.0 / 1280.0)).log10()) as i32;
        writeln!(out, "{value},").unwrap();
    }
    out.push_str("];\n");
    // Kaiser-Bessel-derived half-window, alpha=5, 257-point symmetric
    // kernel. Its rounded values agree with Table 6.33.
    let kernel: Vec<_> = (0..=256)
        .map(|i| {
            let x = f64::from(i) / 128.0 - 1.0;
            bessel_i0(5.0 * PI * (1.0 - x * x).max(0.0).sqrt())
        })
        .collect();
    let total: f64 = kernel.iter().sum();
    let mut sum = 0.0;
    let window: Vec<_> = kernel[..256]
        .iter()
        .map(|x| {
            sum += x;
            (sum / total).sqrt()
        })
        .collect();
    array(&mut out, "WINDOW", &window);
    for (name, size) in [("LONG", 512), ("SHORT", 256)] {
        let angles: Vec<_> = (0..size / 4)
            .map(|k| 2.0 * PI * f64::from(8 * k + 1) / f64::from(8 * size))
            .collect();
        array(
            &mut out,
            &format!("{name}_COS"),
            &angles.iter().map(|x| -x.cos()).collect::<Vec<_>>(),
        );
        array(
            &mut out,
            &format!("{name}_SIN"),
            &angles.iter().map(|x| -x.sin()).collect::<Vec<_>>(),
        );
    }
    array(
        &mut out,
        "ROOT_COS",
        &(0..128)
            .map(|k| (2.0 * PI * f64::from(k) / 128.0).cos())
            .collect::<Vec<_>>(),
    );
    array(
        &mut out,
        "ROOT_SIN",
        &(0..128)
            .map(|k| (2.0 * PI * f64::from(k) / 128.0).sin())
            .collect::<Vec<_>>(),
    );
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("numeric.rs"),
        out,
    )
    .unwrap();
}
