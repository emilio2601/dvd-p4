//! `CoreAudio` layout query from Apple SDK API declarations, not codec source.
//! See docs/AC3.md for property and channel-label provenance.
#![allow(unsafe_code)]
use super::SurroundMap;
use cpal::traits::DeviceTrait;
use std::{ffi::c_void, ptr};

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}
#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}
#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioFormatGetProperty(
        property: u32,
        specifier_size: u32,
        specifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(
        allocator: *const c_void,
        bytes: *const u8,
        count: isize,
        encoding: u32,
        external: u8,
    ) -> *const c_void;
    fn CFRelease(value: *const c_void);
}
const fn code(bytes: [u8; 4]) -> u32 {
    u32::from_be_bytes(bytes)
}

pub(super) fn device_map(device: &cpal::Device) -> Option<SurroundMap> {
    let id = device.id().ok()?;
    let bytes = id.id().as_bytes();
    let length = isize::try_from(bytes.len()).ok()?;
    // SAFETY: The byte slice remains live through this synchronous copy. A null
    // allocator selects the default allocator; 0x08000100 is UTF-8 in CFString.h.
    let uid =
        unsafe { CFStringCreateWithBytes(ptr::null(), bytes.as_ptr(), length, 0x0800_0100, 0) };
    if uid.is_null() {
        return None;
    }
    let mut object = 0_u32;
    let mut size = 4;
    let address = Address {
        selector: code(*b"uidd"),
        scope: code(*b"glob"),
        element: 0,
    };
    // SAFETY: All pointers refer to live, correctly sized and aligned values.
    // The qualifier is a CFStringRef, not the bytes of the string.
    let status = unsafe {
        AudioObjectGetPropertyData(
            1,
            &raw const address,
            u32::try_from(size_of_val(&uid)).unwrap(),
            (&raw const uid).cast(),
            &raw mut size,
            (&raw mut object).cast(),
        )
    };
    // SAFETY: uid is the non-null owned object returned by Create above.
    unsafe { CFRelease(uid) };
    if status != 0 || size != 4 || object == 0 {
        return None;
    }
    let address = Address {
        selector: code(*b"srnd"),
        scope: code(*b"outp"),
        element: 0,
    };
    // AudioChannelLayout header: three UInt32 fields; each description is five
    // 32-bit words (label, flags, three Float32 coordinates). Only six speakers
    // are supported. Larger or unknown layouts safely fall back to stereo.
    let mut layout = [0_u32; 33];
    let mut size = 132;
    // SAFETY: layout is an aligned 132-byte writable buffer and size supplies
    // its exact bound. No qualifier is required by this property.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &raw const address,
            0,
            ptr::null(),
            &raw mut size,
            layout.as_mut_ptr().cast(),
        )
    };
    if status != 0 || !(12..=132).contains(&size) {
        return None;
    }
    normalize(layout, size)
}

fn normalize(mut layout: [u32; 33], mut size: u32) -> Option<SurroundMap> {
    if layout[0] != 0 {
        let (property, specifier) = if layout[0] == 1 << 16 {
            (code(*b"cmpb"), layout[1])
        } else {
            (code(*b"cmpl"), layout[0])
        };
        size = 132;
        // SAFETY: Four-byte specifier and bounded, aligned output storage match
        // AudioFormat.h ChannelLayoutForTag / ChannelLayoutForBitmap contracts.
        let status = unsafe {
            AudioFormatGetProperty(
                property,
                4,
                (&raw const specifier).cast(),
                &raw mut size,
                layout.as_mut_ptr().cast(),
            )
        };
        if status != 0 || size != 132 {
            return None;
        }
    }
    if size != 132 || layout[2] != 6 {
        return None;
    }
    let mut indices = [0; 6];
    for (channel, index) in indices.iter_mut().enumerate() {
        *index = match layout[3 + channel * 5] {
            1 => 0,
            2 => 1,
            3 => 2,
            4 => 3,
            5 | 10 | 33 => 4,
            6 | 11 | 34 => 5,
            _ => return None,
        };
    }
    SurroundMap::from_indices(indices)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn apple_layout_expansion_and_unknown_layout_rejection() {
        let mut layout = [0; 33];
        layout[0] = (121 << 16) | 6; // SDK kAudioChannelLayoutTag_MPEG_5_1_A.
        assert_eq!(normalize(layout, 12), Some(SurroundMap::STANDARD));
        layout[0] = 1 << 16;
        layout[1] = 0x3f; // FL, FR, FC, LFE, LS, RS bitmap bits.
        assert_eq!(normalize(layout, 12), Some(SurroundMap::STANDARD));
        layout = [0; 33];
        layout[2] = 6;
        for (i, label) in [1, 3, 2, 5, 6, 4].into_iter().enumerate() {
            layout[3 + i * 5] = label;
        }
        assert_eq!(
            normalize(layout, 132).unwrap().indices(),
            [0, 2, 1, 4, 5, 3]
        );
        layout[3] = 999;
        assert!(normalize(layout, 132).is_none());
        layout[3] = 2; // duplicate right; missing left.
        assert!(normalize(layout, 132).is_none());
        assert!(normalize(layout, 112).is_none());
    }
}
