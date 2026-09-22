// ISO/IEC 11172-3:1993, 2.4.3.3.5 and Tables B.1, B.3.
#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
use std::{env, f64::consts::PI, fmt::Write, fs, path::PathBuf};
mod window_seed;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=window_seed.rs");
    let mut out = String::new();
    out.push_str("pub const SCALE: [f32; 63] = [\n");
    for index in 0..63 {
        writeln!(
            out,
            "{:.9e},",
            2_f64.powf(1.0 - f64::from(index) / 3.0) as f32
        )
        .unwrap();
    }
    out.push_str("];\npub const MATRIX: [[f32; 32]; 64] = [\n");
    for row in 0..64 {
        out.push('[');
        for band in 0..32 {
            let angle = f64::from((16 + row) * (2 * band + 1)) * PI / 64.0;
            // Exact mathematical zero avoids spurious energy at row 16.
            let value = if row == 16 { 0.0 } else { angle.cos() as f32 };
            write!(out, "{value:.9e},").unwrap();
        }
        out.push_str("],\n");
    }
    out.push_str("];\npub const WINDOW: [f32; 512] = [\n");
    let mut half = [0_i32; 257];
    let mut value = 0;
    for (destination, delta) in half.iter_mut().zip(window_seed::WINDOW_DELTAS) {
        value += delta;
        *destination = value;
    }
    for index in 0..512 {
        let value = if index <= 256 {
            half[index]
        } else {
            half[512 - index] * if index % 64 == 0 { 1 } else { -1 }
        };
        writeln!(out, "{:.9e},", value as f32 / 65_536.0).unwrap();
    }
    out.push_str("];\n");
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("numeric.rs"),
        out,
    )
    .unwrap();
}
