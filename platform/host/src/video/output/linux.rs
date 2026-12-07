//! X11 `RandR` 1.3, sections 7.1 and 9.2: output properties and connector types.
//! <https://xorg.freedesktop.org/archive/current/doc/randrproto/randrproto.txt>

mod drm;

use glium::winit::{monitor::MonitorHandle, platform::x11::MonitorHandleExtX11, window::Window};
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::{collections::HashMap, error::Error};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::{ConnectionExt as _, ModeFlag, Rotation},
        xproto::{AtomEnum, ConnectionExt as _},
    },
    rust_connection::RustConnection,
};

type Metadata = HashMap<u32, (bool, &'static str)>;

// RandR 1.3, sections 5 and 7: active CRTC mode and explicit Interlace flag.
pub(super) fn current(window: &Window) -> Option<super::OutputInfo> {
    if !matches!(
        window.display_handle().ok()?.as_raw(),
        RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)
    ) {
        return None;
    }
    let monitor = window.current_monitor()?;
    let query = || -> Result<super::OutputInfo, Box<dyn Error>> {
        let (connection, screen) = x11rb::connect(None)?;
        connection.randr_query_version(1, 3)?.reply()?;
        let resources = connection
            .randr_get_screen_resources_current(connection.setup().roots[screen].root)?
            .reply()?;
        let crtc = connection
            .randr_get_crtc_info(monitor.native_id(), resources.config_timestamp)?
            .reply()?;
        let Some(mode) = resources.modes.iter().find(|mode| mode.id == crtc.mode) else {
            return Ok(super::OutputInfo::default());
        };
        let interlaced = mode.mode_flags.contains(ModeFlag::INTERLACE);
        let rates = super::rates(
            mode.dot_clock,
            mode.htotal,
            mode.vtotal,
            interlaced,
            mode.mode_flags.contains(ModeFlag::DOUBLE_SCAN),
        );
        let composite = crtc
            .outputs
            .iter()
            .filter_map(|&id| connector_type(&connection, id).ok().flatten())
            .reduce(|a, b| if b.0 { b } else { a });
        let name = monitor.name();
        let composite = if std::env::var("DVDP4_COMPOSITE_OUTPUT")
            .ok()
            .as_deref()
            .is_some_and(|selected| name.as_deref() == Some(selected))
        {
            Some((true, "override"))
        } else {
            composite
                .or_else(|| super::classify(None, name.as_deref()).map(|source| (true, source)))
        };
        let transform = connection
            .randr_get_crtc_transform(monitor.native_id())?
            .reply()?;
        let t = transform.current_transform;
        let identity = t.matrix11 == 65536
            && t.matrix22 == 65536
            && t.matrix33 == 65536
            && [
                t.matrix12, t.matrix13, t.matrix21, t.matrix23, t.matrix31, t.matrix32,
            ]
            .iter()
            .all(|&x| x == 0);
        let position = window.inner_position().ok();
        let size = window.inner_size();
        Ok(super::OutputInfo {
            name,
            composite,
            raster: Some((u32::from(mode.width), u32::from(mode.height))),
            scan: if interlaced {
                super::ScanMode::Interlaced
            } else {
                super::ScanMode::Progressive
            },
            frame_rate: rates.map(|r| r.0),
            field_rate: rates.and_then(|r| r.1),
            native_fullscreen: identity
                && crtc.rotation == Rotation::ROTATE0
                && position.is_some_and(|p| p.x == i32::from(crtc.x) && p.y == i32::from(crtc.y))
                && size.width == u32::from(mode.width)
                && size.height == u32::from(mode.height),
        })
    };
    match query() {
        Ok(info) => Some(info),
        Err(error) => {
            crate::diagnostic_log!("video active mode unavailable: {error}");
            None
        }
    }
}

pub(super) fn composite_monitor(
    window: &Window,
    monitors: Vec<MonitorHandle>,
) -> Option<(MonitorHandle, &'static str)> {
    if !matches!(
        window.display_handle().ok()?.as_raw(),
        RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)
    ) {
        return None;
    }
    let metadata = connector_metadata().unwrap_or_else(|error| {
        crate::diagnostic_log!("video connector metadata unavailable: {error}");
        Metadata::new()
    });
    // Select a typed composite connector before any name fallback.
    for monitor in &monitors {
        if let Some(&(true, source)) = metadata.get(&monitor.native_id()) {
            return Some((monitor.clone(), source));
        }
    }
    monitors.into_iter().find_map(|monitor| {
        let source = super::classify(
            metadata.get(&monitor.native_id()).copied(),
            monitor.name().as_deref(),
        )?;
        crate::diagnostic_log!(
            "video composite detection uses name fallback: connector type is unavailable"
        );
        Some((monitor, source))
    })
}

fn property(
    connection: &RustConnection,
    output: u32,
    name: &[u8],
    kind: AtomEnum,
) -> Result<Option<u32>, Box<dyn Error>> {
    let atom = connection.intern_atom(true, name)?.reply()?.atom;
    if atom == 0 {
        return Ok(None);
    }
    let reply = connection
        .randr_get_output_property(output, atom, AtomEnum::ANY, 0, 1, false, false)?
        .reply()?;
    let valid_type = reply.type_ == u32::from(kind)
        || (kind == AtomEnum::INTEGER && reply.type_ == u32::from(AtomEnum::CARDINAL));
    if !valid_type || reply.bytes_after != 0 || reply.format != 32 || reply.num_items != 1 {
        return Ok(None);
    }
    // RustConnection uses native byte order for X11 property data.
    Ok(reply
        .data
        .as_slice()
        .try_into()
        .ok()
        .map(u32::from_ne_bytes))
}

fn connector_type(
    connection: &RustConnection,
    output: u32,
) -> Result<Option<(bool, &'static str)>, Box<dyn Error>> {
    if let Some(atom) = property(connection, output, b"ConnectorType", AtomEnum::ATOM)? {
        let name = connection.get_atom_name(atom)?.reply()?.name;
        if !matches!(name.as_slice(), b"unknown" | b"TV") {
            return Ok(Some((name == b"TV-Composite", "randr")));
        }
    }
    if let Some(id) = property(connection, output, b"CONNECTOR_ID", AtomEnum::INTEGER)? {
        return Ok(drm::connector_type(id)?.map(|kind| (kind == drm::COMPOSITE, "drm")));
    }
    Ok(None)
}

fn connector_metadata() -> Result<Metadata, Box<dyn Error>> {
    let (connection, screen) = x11rb::connect(None)?;
    connection.randr_query_version(1, 3)?.reply()?;
    let resources = connection
        .randr_get_screen_resources_current(connection.setup().roots[screen].root)?
        .reply()?;
    let mut result = Metadata::new();
    for output in resources.outputs {
        let info = connection
            .randr_get_output_info(output, resources.config_timestamp)?
            .reply()?;
        if info.crtc == 0 {
            continue;
        }
        match connector_type(&connection, output) {
            Ok(Some(metadata)) => {
                // A cloned CRTC can drive more than one output.
                let current = result.entry(info.crtc).or_insert(metadata);
                if metadata.0 {
                    *current = metadata;
                }
            }
            Ok(None) => {}
            Err(error) => {
                crate::diagnostic_log!("video connector type unavailable output={output}: {error}");
            }
        }
    }
    Ok(result)
}
