use dvd_p4_mpeg2::DecodeLimits;

fn main() {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    let limits = DecodeLimits::default();
    log::info!("DVD-P4 BRINGUP READY");
    log::info!(
        "decoder_limits width={} height={} unit_bytes={}",
        limits.max_width,
        limits.max_height,
        limits.max_unit_bytes
    );
}
